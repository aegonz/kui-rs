//! Boundary-level raster cache (ADR-002 — Phase 4 GPU read side).
//!
//! Owns the snapshot textures for `RepaintBoundary` subtrees that have
//! been promoted from per-frame retained tessellation
//! (`DrawBatch::BoundaryGeometry`) to a single textured-quad composite
//! (`DrawBatch::RasterCacheComposite`). Promotion is driven by the
//! boundary geometry cache's `consecutive_cache_hits` counter reaching
//! `Layer::raster_cache_state::PROMOTION_THRESHOLD`.
//!
//! Naming: this is distinct from `UnifiedRenderer::raster_cache`,
//! which is the *glyph* raster cache (`text::GlyphRasterCache`). The
//! field on the renderer is named `boundary_raster_cache` to make the
//! difference unambiguous.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use wgpu::{BindGroup, CommandEncoder, Texture, TextureView};

use crate::interaction::ElementId;
use crate::layout::{EdgeInsets, Rect};
use crate::metrics::metrics;
use crate::render::Primitive;
use crate::render::primitives::PathPrimitive;
use crate::style::{LineCap, LineJoin};

use super::super::line_aa::LINE_AA_LUT_RANGE;
use super::super::tessellation::FEATHERING;
use super::boundary_cache::CachedSegment;
use super::render_passes::SlotZeroUniforms;
use super::shapes::SDF_ROUNDED_RECT_PADDING;
use super::support::{GeometryPipeline, ScissorRect};

/// GPU resources backing one snapshot, split from the scalar
/// bookkeeping (audit J4) so the budget / LRU logic on
/// [`BoundaryRasterCache`] is testable without a `wgpu::Device`:
/// tests instantiate the cache with `H = ()` instead of manufacturing
/// invalid `Arc<Texture>` handles.
///
/// The fields are reference-counted because the scratch texture sits
/// alive across frames (unlike the per-frame blur / shader-effect
/// scratch outputs that return to the pool at `finalize_frame`). The
/// composite pass references the bind group from a
/// `DrawBatch::RasterCacheComposite` — by the time the composite draw
/// issues, `last_used_frame` has already been bumped.
#[derive(Debug)]
pub(super) struct BoundaryGpuHandles {
    /// Backing GPU texture (kept alive by `Arc` so the view + bind
    /// group stay valid).
    #[allow(dead_code)]
    pub(super) texture: Arc<Texture>,
    /// Texture view bound by the composite pass.
    #[allow(dead_code)]
    pub(super) view: Arc<TextureView>,
    /// Pre-built texture bind group consumed by the composite shader
    /// at the matching `DrawBatch::RasterCacheComposite`.
    pub(super) bind_group: Arc<BindGroup>,
}

/// One snapshotted retained-boundary raster.
///
/// Generic over the GPU-handle payload `H` so the bookkeeping logic
/// (byte budget, LRU order) runs against the production code paths in
/// device-free unit tests (`H = ()`). Production code always uses the
/// default [`BoundaryGpuHandles`].
#[derive(Debug)]
pub(super) struct BoundaryRasterSnapshot<H = BoundaryGpuHandles> {
    /// GPU resources backing the snapshot (texture + view + composite
    /// bind group). `()` in scalar-only bookkeeping tests.
    pub(super) handles: H,
    /// Quantised snapshot dimensions in physical pixels (allocator
    /// rounds up to a 64-pixel multiple per `ScratchTexturePool`).
    pub(super) snapshot_size: (u32, u32),
    /// Used pixels inside the (possibly larger quantised) snapshot
    /// texture. The composite samples
    /// `uv ∈ [0, used_w / snapshot_w] × [0, used_h / snapshot_h]`.
    pub(super) used_size: (u32, u32),
    /// Frame number this snapshot was captured. Used by the
    /// `captured_this_frame` flag the composite-side dispatch checks
    /// (the capture frame still draws via `BoundaryGeometry`; the
    /// composite swap engages from the *next* cache-hit frame).
    /// Read by telemetry + future demotion-on-stale-snapshot paths.
    #[allow(dead_code)]
    pub(super) captured_frame: u64,
    /// Frame number this snapshot was last composited. Updated each
    /// time the boundary emits a `RasterCacheComposite`. Drives LRU
    /// eviction when the cache exceeds its byte budget.
    pub(super) last_used_frame: u64,
    /// The physical pixel of the frame the body was captured in that the
    /// snapshot's first texel is: [`snapshot_origin`] of the bounds it was
    /// captured over. The composite puts it as many whole pixels from
    /// there as the body has moved since ([`composite_origin`]).
    pub(super) origin: [f32; 2],
    /// Whether the snapshot holds a rounded rect's antialiased edge: the
    /// body draws with [`GeometryPipeline::RoundedRect`], as a rect with
    /// rounded corners, filled or stroked, an inset shadow and a drop shadow
    /// with rounded corners or a spread do. Such a snapshot is composited
    /// only an even number of physical pixels from where it was captured
    /// ([`composite_origin`]).
    pub(super) rounded_rect_edges: bool,
    /// The bounds the snapshot was captured over, in the coordinates of
    /// the retained vertices the texture was rendered from
    /// ([`RasterCaptureJob::capture_bounds`]): what the body draws, short
    /// of its antialiased edges. Kept here for diagnostics.
    #[allow(dead_code)]
    pub(super) capture_bounds: Rect,
}

impl<H> BoundaryRasterSnapshot<H> {
    /// Bytes consumed by this snapshot's RGBA8 backing texture.
    pub(super) fn byte_size(&self) -> u64 {
        u64::from(self.snapshot_size.0) * u64::from(self.snapshot_size.1) * 4
    }
}

/// LRU-evicted store of boundary raster snapshots keyed by the
/// boundary's `ElementId`.
///
/// The renderer holds one instance. Insertion happens at promotion
/// time (after `consecutive_cache_hits` reaches the threshold and the
/// snapshot capture pass writes the texture). Removal happens on:
/// - slice cache miss for a previously-promoted boundary,
/// - a cache hit the boundary's entry cannot answer: one of another
///   capture (PF-1), or under a clip its population did not cover
///   (PF-17),
/// - cache-version mismatch (viewport / scale / atlas generation),
/// - a hit that shows another body of the capture than the snapshot was
///   made from (the capture under another ancestor clip),
/// - LRU eviction when the budget is exceeded,
/// - `finalize_frame` eviction of the matching
///   `BoundaryGeometryCache` entry whose `last_used_frame` is stale,
/// - exhaustion of the boundary buffers, which drops every
///   `BoundaryGeometryCache` entry at once (PF-25).
///
/// Generic over the snapshot's GPU-handle payload `H` (see
/// [`BoundaryRasterSnapshot`]); every method below is pure
/// bookkeeping, so unit tests drive the byte budget and LRU order with
/// `H = ()` — no `wgpu::Device`, no unsafe handle fabrication.
#[derive(Debug)]
pub(super) struct BoundaryRasterCache<H = BoundaryGpuHandles> {
    /// Looked up for every promoted boundary on every frame; FxHash because
    /// ids are internal (no HashDoS exposure).
    entries: FxHashMap<ElementId, BoundaryRasterSnapshot<H>>,
    /// Soft byte budget. When exceeded, the oldest entries (by
    /// `last_used_frame`) are evicted until back under budget.
    budget_bytes: u64,
}

impl<H> BoundaryRasterCache<H> {
    /// Default soft budget: 64 MiB, matching `ScratchTexturePool`.
    pub(super) const DEFAULT_BUDGET_MB: u64 = 64;

    pub(super) fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
            budget_bytes: Self::DEFAULT_BUDGET_MB * 1024 * 1024,
        }
    }

    /// Number of snapshots currently held. Used by tests; not on the
    /// hot path.
    #[allow(dead_code)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// True iff a snapshot is present for `id`. Used by tests.
    #[cfg(test)]
    pub(super) fn contains(&self, id: ElementId) -> bool {
        self.entries.contains_key(&id)
    }

    /// Retrieve a snapshot for read. Does NOT bump `last_used_frame`
    /// — callers that record a composite must use [`Self::touch`].
    pub(super) fn get(&self, id: ElementId) -> Option<&BoundaryRasterSnapshot<H>> {
        self.entries.get(&id)
    }

    /// Bump `last_used_frame` on the snapshot keyed by `id`, returning
    /// it for read. Called from the composite-emission path.
    pub(super) fn touch(
        &mut self,
        id: ElementId,
        frame: u64,
    ) -> Option<&BoundaryRasterSnapshot<H>> {
        let entry = self.entries.get_mut(&id)?;
        entry.last_used_frame = frame;
        Some(&*entry)
    }

    /// Insert a freshly-captured snapshot. Evicts under budget pressure.
    pub(super) fn insert(&mut self, id: ElementId, snapshot: BoundaryRasterSnapshot<H>) {
        // If we're overwriting an existing entry, drop it first so the
        // budget math reflects only the new entry.
        self.entries.insert(id, snapshot);
        self.enforce_budget();
    }

    /// Remove a snapshot, returning it if it existed. The caller may
    /// drop it immediately — the `Arc<Texture>` keeps the GPU resource
    /// alive only as long as the texture view / bind group are also
    /// referenced. Returning the snapshot lets callers extract metrics
    /// before drop.
    pub(super) fn remove(&mut self, id: ElementId) -> Option<BoundaryRasterSnapshot<H>> {
        self.entries.remove(&id)
    }

    /// Drop all entries. Called when the boundary geometry cache is
    /// dropped wholesale: on a cache version mismatch, and when the
    /// boundary buffers are exhausted (PF-25).
    #[allow(dead_code)]
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Sum of `byte_size` across all entries. Used by tests + telemetry.
    #[allow(dead_code)]
    pub(super) fn total_bytes(&self) -> u64 {
        self.entries.values().map(|snap| snap.byte_size()).sum()
    }

    /// Shrink the byte budget so tests can exercise eviction without
    /// allocating tens of MiB of GPU memory. Test-only.
    #[cfg(test)]
    pub(super) fn set_budget_bytes_for_test(&mut self, budget: u64) {
        self.budget_bytes = budget;
    }

    /// Evict the oldest entries (by `last_used_frame`) until total
    /// bytes fall back under the budget. Called from `insert` after
    /// an addition.
    fn enforce_budget(&mut self) {
        let mut total = self.total_bytes();
        if total <= self.budget_bytes {
            return;
        }
        // Sort ids by ascending `last_used_frame` so oldest evict
        // first. Building a Vec is fine — cache size is bounded by
        // ~tens of entries in practice.
        let mut ordered: Vec<(ElementId, u64)> = self
            .entries
            .iter()
            .map(|(id, snap)| (*id, snap.last_used_frame))
            .collect();
        ordered.sort_by_key(|(_, last)| *last);
        for (id, _) in ordered {
            if total <= self.budget_bytes {
                break;
            }
            if let Some(snap) = self.entries.remove(&id) {
                total = total.saturating_sub(snap.byte_size());
            }
        }
    }
}

impl<H> Default for BoundaryRasterCache<H> {
    fn default() -> Self {
        Self::new()
    }
}

/// One pending snapshot capture queued during tessellation.
///
/// The capture pass renders the boundary's retained tessellation
/// (the `segments` from its `BoundaryGeometryCache`) into a scratch
/// texture that holds every whole physical pixel the body can colour
/// ([`snapshot_size`] of `capture_bounds`). The vertex shaders translate
/// their world-space vertex positions by the first of those pixels
/// ([`snapshot_origin`], via the `origin_offset` uniform lane — see
/// ADR-002), so that pixel lands at (0, 0) in the scratch and every
/// texel is one pixel of the frame the body was captured in.
#[derive(Debug, Clone)]
pub(super) struct RasterCaptureJob {
    /// Element id of the `RepaintBoundary` being snapshotted. Matches
    /// the key both this cache and `BoundaryGeometryCache` use.
    pub(super) boundary_id: ElementId,
    /// The capture whose retained geometry `segments` copies. The capture
    /// pass runs the job only while the boundary's entry still holds that
    /// capture (PF-1).
    pub(super) capture_id: crate::render::BoundaryCaptureId,
    /// Copy of the boundary's cached segments. We can't borrow them
    /// from the cache because the capture pass needs `&self` while
    /// the cache is `&mut self`-borrowed.
    pub(super) segments: Vec<CachedSegment>,
    /// The bounds of what the boundary's body draws where it was
    /// captured ([`snapshot_bounds`]): the coordinates of the retained
    /// vertices in `segments`, which is what the capture pass draws. A
    /// boundary that has moved since its capture is drawn somewhere else
    /// by now (its slices carry the move as `replay_delta`, and the
    /// composite places the snapshot there), but its vertices have not
    /// moved, so the capture's origin does not move either (PF-18).
    pub(super) capture_bounds: Rect,
    /// Physical-pixel scale factor used for the snapshot size and the
    /// origin_offset multiplier.
    pub(super) scale_factor: f32,
}

/// How far past the outline of what it draws a geometry pipeline draws, in
/// physical pixels, at the most: what a body colours past the bounds its
/// primitives give, which stop at that outline.
///
/// A rounded rect's quad reaches farthest, [`SDF_ROUNDED_RECT_PADDING`]
/// past the rect, so that its antialiased edge is drawn whole; an inset
/// shadow's, and a drop shadow's with rounded corners or a spread, is a
/// rounded rect's. A line's antialiased edge reaches
/// [`LINE_AA_LUT_RANGE`] past its stroke, and the feather of a path, a
/// circle or a sharp rect's stroke [`FEATHERING`] at most.
pub(super) const GEOMETRY_REACH_PX: f32 = SDF_ROUNDED_RECT_PADDING
    .max(LINE_AA_LUT_RANGE)
    .max(FEATHERING);

/// The bounds of what `body` draws, in logical pixels, short of the
/// antialiased edges: `paint_bounds`, the fold of its primitives' bounds,
/// and the stroke of each of its paths past the path's points.
///
/// Every primitive's bounds take its stroke in but a path's, which are
/// those of its points. A stroke draws half its width to either side of
/// them, and farther at a join or a cap: lyon, which tessellates it, keeps
/// a miter whose tip lies up to `miter_limit` stroke widths from its point
/// and bevels or clips a longer one, and a square cap's corners lie √2 half
/// widths from the end point. The antialiased edges past all of it are
/// [`GEOMETRY_REACH_PX`], which the snapshot adds in physical pixels.
pub(super) fn snapshot_bounds(body: &[Primitive], paint_bounds: Rect) -> Rect {
    body.iter().fold(paint_bounds, |bounds, primitive| {
        let Primitive::Path(path) = primitive else {
            return bounds;
        };
        let reach = path_stroke_reach(path);
        match path.world_bounds() {
            Some(points) if reach > 0.0 => bounds.union(&points.outset(EdgeInsets::all(reach))),
            _ => bounds,
        }
    })
}

/// How far from its points `path`'s stroke draws, in logical pixels: half
/// its width, times what its joins and caps add (see [`snapshot_bounds`]).
fn path_stroke_reach(path: &PathPrimitive) -> f32 {
    let Some(stroke) = path.stroke.filter(|stroke| !stroke.is_none()) else {
        return 0.0;
    };
    let join = match stroke.line_join {
        LineJoin::Miter | LineJoin::MiterClip => 2.0 * stroke.miter_limit.max(1.0),
        LineJoin::Round | LineJoin::Bevel => 1.0,
    };
    let cap = match stroke.line_cap {
        LineCap::Square => std::f32::consts::SQRT_2,
        LineCap::Butt | LineCap::Round => 1.0,
    };
    stroke.width / 2.0 * join.max(cap)
}

/// The physical pixel the snapshot of a boundary whose body draws within
/// `capture_bounds` ([`snapshot_bounds`]) begins at, in the frame the body
/// was captured in: the pixel that holds the corner of those bounds moved
/// up and left by [`GEOMETRY_REACH_PX`], the first one the body's
/// antialiased edges can colour, or the one before it where that one is odd.
///
/// A snapshot holds whole pixels of that frame. The capture pass draws the
/// retained geometry moved by a whole number of pixels, so it samples the
/// geometry where the frame's own pixels do, and the composite puts each
/// texel back on one pixel. Drawn from the bounds as they are, a body whose
/// bounds lie between pixels (a stroke one pixel wide along a whole
/// coordinate has them) is rasterised on another grid than the frame's, and
/// the composite, which samples between texels, shows every pixel mixed
/// with its neighbour.
///
/// The origin is even, so where the first pixel the body can colour is odd
/// the snapshot holds a column or a row more than the body colours. A
/// rounded rect's edge does not depend on it: its antialiasing width is the
/// L1 norm of the gradient of its distance to the edge at the pixel itself
/// (`aa_width` in `rounded_rect.wgsl`), so the capture pass draws that edge
/// as the frame does, within a level of a channel, whichever pixel the
/// snapshot begins on.
pub(super) fn snapshot_origin(capture_bounds: Rect, scale_factor: f32) -> [f32; 2] {
    let first = |from: f32| 2.0 * ((from * scale_factor - GEOMETRY_REACH_PX) / 2.0).floor();
    [first(capture_bounds.left()), first(capture_bounds.top())]
}

/// The size, in physical pixels, of the snapshot of a boundary whose body
/// draws within `capture_bounds`: what the capture pass draws into, and
/// what the composite samples. It is every pixel the body can colour, from
/// [`snapshot_origin`] to the pixel that holds the bounds' bottom-right
/// corner moved down and right by [`GEOMETRY_REACH_PX`].
pub(super) fn snapshot_size(capture_bounds: Rect, scale_factor: f32) -> (u32, u32) {
    let [left, top] = snapshot_origin(capture_bounds, scale_factor);
    let side = |from: f32, to: f32| {
        ((to * scale_factor + GEOMETRY_REACH_PX).ceil() - from).max(1.0) as u32
    };
    (
        side(left, capture_bounds.right()),
        side(top, capture_bounds.bottom()),
    )
}

/// The physical pixel a promoted boundary's snapshot is composited from, or
/// `None` in a frame that cannot show it.
///
/// `origin` is the snapshot's first pixel in the frame it was captured in
/// ([`BoundaryRasterSnapshot::origin`]). `captured` are the paint bounds of
/// the body where it was captured, and `now` the same bounds where the
/// boundary stands, `replay_delta` away. A texel is a pixel of the frame
/// only when that move is a whole number of physical pixels on both axes.
/// After any other move the composite would sample between texels: a
/// picture of the body softened and placed on the pixel grid, where its
/// geometry is drawn at the place it has moved to. The caller replays the
/// retained geometry in such a frame, and composites the snapshot again in
/// the next one that stands on whole pixels.
///
/// The test is exact. A move that a sum of `f32` steps left a rounding error
/// off whole pixels (ten steps of 0.1 px make 1.0000001) replays the
/// geometry on every frame it stands there. A tolerance would composite the
/// body up to that error from where its geometry is drawn, and a sharp edge
/// that lies on a pixel's centre would take or leave that pixel against
/// what the geometry draws; a replay costs time and never a wrong pixel.
///
/// The snapshot goes `origin` moved by that number of pixels. The number is
/// read off the two bounds and rounded: neither needs to lie on the pixel
/// grid, and the sum that moved one of them is not exact, so the corner of
/// `now` can fall in another pixel than the snapshot's first one moved.
///
/// `even_moves_only` is the snapshot's
/// [`rounded_rect_edges`](BoundaryRasterSnapshot::rounded_rect_edges). Such
/// a snapshot is composited only after a move by an even number of physical
/// pixels on both axes, and the caller replays the geometry after an odd
/// one. That costs a replay and never a pixel: a rounded rect's
/// antialiasing width is the L1 norm of the gradient of its distance to the
/// edge at the pixel itself, so its edge is drawn the same, within a level
/// of a channel, at any whole-pixel offset, in the snapshot as in the frame.
pub(super) fn composite_origin(
    origin: [f32; 2],
    captured: Rect,
    now: Rect,
    replay_delta: Option<crate::layout::Transform2D>,
    scale_factor: f32,
    even_moves_only: bool,
) -> Option<[f32; 2]> {
    let whole = |logical: f32| (logical * scale_factor).fract() == 0.0;
    if replay_delta.is_some_and(|delta| !(whole(delta.tx()) && whole(delta.ty()))) {
        return None;
    }
    let pixels = |from: f32, to: f32| ((to - from) * scale_factor).round();
    let moved = [
        pixels(captured.left(), now.left()),
        pixels(captured.top(), now.top()),
    ];
    if even_moves_only && moved.iter().any(|axis| axis % 2.0 != 0.0) {
        return None;
    }
    Some([origin[0] + moved[0], origin[1] + moved[1]])
}

/// Whether a snapshot of a body that draws within `capture_bounds` fits a
/// scratch texture, whose sides are `max_dimension` at most
/// (`ScratchTexturePool::max_dimension`).
///
/// A larger boundary must not be promoted. The pool clamps the texture it
/// hands out, so the capture pass would draw only the part of the boundary
/// that fits, and the composite, which puts the snapshot's texels on as
/// many pixels as the body can colour, would run past the texture's edge
/// and show its edge texels over the rest. On a device whose own limit is lower
/// than the pool's cap the texture could not be created at all, and wgpu
/// would reject the frame's command buffer.
pub(super) fn snapshot_fits(capture_bounds: Rect, scale_factor: f32, max_dimension: u32) -> bool {
    let (width, height) = snapshot_size(capture_bounds, scale_factor);
    width <= max_dimension && height <= max_dimension
}

/// Output record consumed by `DrawBatch::RasterCacheComposite` in the
/// main pass. Holds the cloned snapshot texture bind group plus the
/// per-frame composite uniform bind group (allocated from the
/// `frame_arena_pool` at tessellation time so the dispatch path can
/// stay `&self`).
#[derive(Debug, Clone)]
pub(super) struct RasterComposeJob {
    /// Pre-built texture bind group sampling from the snapshot.
    pub(super) texture_bind_group: Arc<BindGroup>,
    /// Per-frame composite uniform bind group (StaticGraphicUniforms
    /// laid out for the `static_graphic_pipeline`). Built upfront in
    /// `emit_raster_cache_composite` so the dispatcher in the main
    /// render pass can borrow `&self` cleanly.
    pub(super) uniform_bind_group: BindGroup,
}

impl super::UnifiedRenderer {
    /// Run the boundary raster capture pass for all jobs enqueued
    /// during tessellation. Each job:
    ///
    /// 1. Acquires a scratch texture that holds every whole physical
    ///    pixel the boundary's body colours where it was captured
    ///    ([`snapshot_size`], quantised by `ScratchTexturePool`).
    /// 2. Renders the boundary's retained `CachedSegment` geometry
    ///    into the scratch in a single offscreen pass using the
    ///    capture-pass uniform bind groups (origin_offset set to
    ///    translate world coords → scratch-local coords).
    /// 3. Builds a composite texture bind group for the snapshot.
    /// 4. Inserts the snapshot into `boundary_raster_cache` and
    ///    marks the matching `BoundaryGeometryCache` entry as
    ///    `raster_promoted = true`.
    ///
    /// A job whose boundary has been captured again since it was enqueued
    /// is skipped: its segments belong to the capture before (PF-1).
    ///
    /// The scratch texture is *not* returned to the
    /// `scratch_textures` pool — the snapshot holds it across frames.
    /// Demotion (cache miss / version mismatch / a hit that shows
    /// another body / LRU eviction) drops the `Arc<Texture>`, releasing
    /// the GPU resource.
    pub(super) fn render_boundary_raster_capture_jobs(
        &mut self,
        encoder: &mut CommandEncoder,
        jobs: &[RasterCaptureJob],
    ) {
        if jobs.is_empty() {
            return;
        }
        profiling::scope!("unified::render_boundary_raster_capture_jobs");

        for job in jobs {
            // PF-1: the job copied the segments of one capture. If the
            // boundary's entry no longer holds that capture (it was
            // dropped, or repopulated from a later one, while the job
            // waited for a main pass), those segments name GPU slots that
            // are free or reused, and the snapshot would be composited
            // for the new capture. A boundary that is still stable reaches
            // the threshold again and enqueues a job of its own.
            if self.entry_holds_capture_of(job) {
                self.capture_one_boundary_snapshot(encoder, job);
            }
        }
    }

    /// Whether the boundary's retained geometry is still the capture
    /// `job` copied its segments from.
    fn entry_holds_capture_of(&self, job: &RasterCaptureJob) -> bool {
        self.boundary_geometry_cache
            .get(&job.boundary_id)
            .is_some_and(|entry| entry.capture_id == job.capture_id)
    }

    /// Capture a single boundary's retained tessellation into a
    /// scratch texture.
    fn capture_one_boundary_snapshot(
        &mut self,
        encoder: &mut CommandEncoder,
        job: &RasterCaptureJob,
    ) {
        // A job is queued only for bounds that fit a scratch texture
        // (`snapshot_fits`), so the key below is not a clamped one.
        let (used_w, used_h) = snapshot_size(job.capture_bounds, job.scale_factor);
        let key = self
            .scratch_textures
            .key(used_w, used_h, self.scratch_format);
        let scratch = self.scratch_textures.acquire(key);

        // Capture-pass uniforms: pseudo-viewport sized to the scratch,
        // origin_offset translates retained world-space pixel coords
        // into scratch-local pixel coords. The retained vertices sit
        // where the boundary was captured, so that is the origin
        // (PF-18): the first whole pixel the body colours there, which
        // keeps the scratch on the frame's pixel grid.
        let pseudo_viewport = [scratch.key.width as f32, scratch.key.height as f32];
        let origin = snapshot_origin(job.capture_bounds, job.scale_factor);
        let origin_offset = [-origin[0], -origin[1]];
        let uniforms = self.build_capture_pass_uniform_bind_groups(pseudo_viewport, origin_offset);

        // Phase B.5: shape pipelines declare a depth-stencil state, so
        // the capture pass needs a matching depth attachment. Boundary
        // raster captures are infrequent (only on promotion); allocate
        // transiently.
        let depth_texture = self.alloc_offscreen_depth_attachment(
            scratch.key.width,
            scratch.key.height,
            "kui_boundary_raster_capture_depth",
        );
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kui_boundary_raster_capture_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &scratch.view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_index_buffer(
                self.boundary_buffers.index_buffer.slice(..),
                wgpu::IndexFormat::Uint32,
            );
            let full_scissor = ScissorRect {
                x: 0,
                y: 0,
                width: scratch.key.width,
                height: scratch.key.height,
            };
            let mut current_pipeline: Option<super::BoundPipeline> = None;
            let mut bound = SlotZeroUniforms::default();

            for segment in &job.segments {
                // ADR-002 capture pass: the boundary's segments are
                // tessellated with `depth = 0.0` (legacy path) into
                // an isolated scratch render-pass with its own depth
                // attachment cleared to 0.0. The capture pass doesn't
                // share the main pass's depth buffer, so opaque /
                // translucent variant selection from `is_opaque` is
                // sufficient — no need for the depth-noop variant
                // here.
                let variant = if segment.is_opaque {
                    super::PipelineVariant::Opaque
                } else {
                    super::PipelineVariant::Translucent
                };
                let desired = super::BoundPipeline::geometry(segment.pipeline, variant);
                if current_pipeline != Some(desired) {
                    self.bind_capture_pass_pipeline(
                        &mut pass,
                        &mut bound,
                        segment.pipeline,
                        segment.is_opaque,
                        &uniforms,
                    );
                    pass.set_index_buffer(
                        self.boundary_buffers.index_buffer.slice(..),
                        wgpu::IndexFormat::Uint32,
                    );
                    current_pipeline = Some(desired);
                }
                // audit C-020 regression: `segment.scissor` is stored
                // in main-viewport space (the wrapper-clip scissor a
                // clip-preserved slice snapshots with), but this
                // pass's attachment is the snapshot-sized scratch.
                // Replaying the raw value fails `set_scissor_rect`
                // validation and wgpu rejects the frame's WHOLE
                // command buffer at submit — nothing draws (black
                // frame). Translate it into scratch-local space with
                // the same `origin_offset` the vertices get and clamp
                // to the scratch extent; a segment the clip excludes
                // entirely draws nothing.
                let Some(scissor) = (match segment.scissor {
                    None => Some(full_scissor),
                    Some(stored) => {
                        stored.translate_clamped(origin_offset[0], origin_offset[1], full_scissor)
                    }
                }) else {
                    continue;
                };
                pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
                pass.draw_indexed(
                    segment.first_index..segment.first_index + segment.index_count,
                    segment.base_vertex,
                    0..1,
                );
                metrics().inc_render_draw_calls(1);
            }
        }

        // Build the composite texture bind group sampling the snapshot.
        let bind_group = self.build_raster_snapshot_texture_bind_group(&scratch);
        self.frame_work.bind_groups_created += 1;

        // Insert into the cache.
        let snapshot = BoundaryRasterSnapshot {
            handles: BoundaryGpuHandles {
                texture: Arc::clone(&scratch.texture),
                view: Arc::clone(&scratch.view),
                bind_group: Arc::new(bind_group),
            },
            snapshot_size: (scratch.key.width, scratch.key.height),
            used_size: (used_w, used_h),
            captured_frame: self.frame_counter,
            last_used_frame: self.frame_counter,
            origin,
            rounded_rect_edges: job
                .segments
                .iter()
                .any(|segment| segment.pipeline == GeometryPipeline::RoundedRect),
            capture_bounds: job.capture_bounds,
        };
        self.boundary_raster_cache.insert(job.boundary_id, snapshot);
        #[cfg(test)]
        {
            self.boundary_raster_captures += 1;
        }

        // Mark the matching boundary cache entry as promoted so the
        // *next* cache-hit frame's emission swap engages.
        if let Some(entry) = self.boundary_geometry_cache.get_mut(&job.boundary_id) {
            entry.raster_promoted = true;
        }
    }

    /// Build the per-job uniform bind groups consumed by the capture
    /// pass. Mirrors `stage_blur_inner_uniforms`, but its uniforms stay off
    /// the uniform ring, each with a bind group of its own, and the
    /// `origin_offset` field is set to translate world-space vertex
    /// coords into scratch-local coords.
    fn build_capture_pass_uniform_bind_groups(
        &mut self,
        pseudo_viewport: [f32; 2],
        origin_offset: [f32; 2],
    ) -> CapturePassUniforms {
        use super::super::line_aa::LINE_AA_INV_LUT_RANGE_HALF;
        use super::super::types::{LineAAUniforms, Uniforms};

        let pseudo_uniforms = Uniforms {
            viewport_size: pseudo_viewport,
            origin_offset,
        };
        let unified_bg = self.frame_arena_pool.alloc_uniform_bind_group(
            &self.queue,
            &self.uniform_bind_group_layout,
            Some("kui_boundary_raster_capture_uniform_bg"),
            bytemuck::cast_slice(&[pseudo_uniforms]),
        );

        // LineAA uses the same struct, with origin_offset packed into
        // the existing free lanes of `viewport_size.zw`.
        let mut line_aa_uniforms = LineAAUniforms::new(
            pseudo_viewport[0],
            pseudo_viewport[1],
            LINE_AA_INV_LUT_RANGE_HALF,
        );
        line_aa_uniforms.viewport_size[2] = origin_offset[0];
        line_aa_uniforms.viewport_size[3] = origin_offset[1];
        let line_aa_bg = self.frame_arena_pool.alloc_uniform_bind_group(
            &self.queue,
            &self.line_aa_uniform_bind_group_layout,
            Some("kui_boundary_raster_capture_line_aa_uniform_bg"),
            bytemuck::cast_slice(&[line_aa_uniforms]),
        );

        CapturePassUniforms {
            unified_bg,
            line_aa_bg,
        }
    }

    /// Bind the right pipeline + boundary vertex buffer + uniform
    /// bind group for a `GeometryPipeline` in the capture pass.
    ///
    /// `is_opaque` selects the B.5.3 pipeline variant (see
    /// [`super::pipeline_variant`]) so the snapshot is rendered the
    /// same way as the live main-pass dispatch. The uniform groups bind
    /// their own arena slices, so they bind at dynamic offset 0.
    fn bind_capture_pass_pipeline<'a>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        bound: &mut SlotZeroUniforms<'a>,
        pipeline: GeometryPipeline,
        is_opaque: bool,
        uniforms: &'a CapturePassUniforms,
    ) {
        match pipeline {
            GeometryPipeline::Unified => {
                let pipeline = if is_opaque {
                    &self.pipeline_opaque
                } else {
                    &self.pipeline
                };
                pass.set_pipeline(pipeline);
                bound.bind(pass, &uniforms.unified_bg, 0);
                pass.set_bind_group(1, self.atlas.bind_group(), &[]);
                pass.set_vertex_buffer(0, self.boundary_buffers.unified.buffer.slice(..));
            }
            GeometryPipeline::RoundedRect => {
                let pipeline = if is_opaque {
                    &self.rounded_rect_pipeline_opaque
                } else {
                    &self.rounded_rect_pipeline
                };
                pass.set_pipeline(pipeline);
                bound.bind(pass, &uniforms.unified_bg, 0);
                pass.set_vertex_buffer(0, self.boundary_buffers.rounded_rect.buffer.slice(..));
            }
            GeometryPipeline::LineAA => {
                let pipeline = if is_opaque {
                    &self.line_aa_pipeline_opaque
                } else {
                    &self.line_aa_pipeline
                };
                pass.set_pipeline(pipeline);
                bound.bind(pass, &uniforms.line_aa_bg, 0);
                pass.set_bind_group(1, &self.line_aa_lut_bind_group, &[]);
                pass.set_vertex_buffer(0, self.boundary_buffers.line_aa.buffer.slice(..));
            }
            GeometryPipeline::PathAA => {
                let pipeline = if is_opaque {
                    &self.path_aa_pipeline_opaque
                } else {
                    &self.path_aa_pipeline
                };
                pass.set_pipeline(pipeline);
                bound.bind(pass, &uniforms.unified_bg, 0);
                pass.set_vertex_buffer(0, self.boundary_buffers.path_aa.buffer.slice(..));
            }
        }
    }

    /// Build the texture bind group sampling from a snapshot's scratch
    /// texture. Reuses `static_graphic_texture_bind_group_layout` and
    /// the linear sampler — the snapshot is a regular RGBA8 texture
    /// like a resolved static graphic, and the composite shader is the
    /// same one.
    fn build_raster_snapshot_texture_bind_group(
        &self,
        scratch: &super::scratch_textures::ScratchTexture,
    ) -> BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui_boundary_raster_snapshot_texture_bg"),
            layout: &self.static_graphic_texture_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&scratch.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.static_graphic_linear_sampler),
                },
            ],
        })
    }
}

/// Per-job uniform bind groups for the capture pass.
struct CapturePassUniforms {
    /// Bind group for unified / rounded-rect / path-AA pipelines (they
    /// share the `Uniforms` layout: viewport_size + origin_offset).
    unified_bg: BindGroup,
    /// Bind group for the line-AA pipeline (uses `LineAAUniforms`).
    line_aa_bg: BindGroup,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Device-free bookkeeping tests. The cache and snapshot are
    // generic over the GPU-handle payload (audit J4), so these tests
    // instantiate `BoundaryRasterCache<()>` and exercise the exact
    // production code paths with `handles: ()` — no wgpu Device, no
    // fabricated `Arc<Texture>` stand-ins.
    //
    // Real-handle Drop coverage (eviction actually releasing GPU
    // resources) lives in `gpu_backed_tests` below, where a wgpu
    // device fixture is available.

    #[test]
    fn empty_cache_reports_zero_len_and_zero_bytes() {
        let cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.total_bytes(), 0);
        assert!(!cache.contains(ElementId::from_raw(1)));
    }

    /// Promoted boundaries are looked up here on every frame, so the table
    /// must hash an id the same way in every cache instead of seeding a
    /// hasher per instance.
    #[test]
    fn caches_hash_an_id_the_same_way() {
        use std::hash::BuildHasher;

        // A fixed-key SipHash would pass the check below too; the table must
        // also keep the fast hasher.
        let _: &rustc_hash::FxBuildHasher = BoundaryRasterCache::<()>::new().entries.hasher();
        let id = ElementId::from_raw(1 << 40);
        let hashes: Vec<u64> = (0..16)
            .map(|_| {
                let cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
                cache.entries.hasher().hash_one(id)
            })
            .collect();
        assert!(
            hashes.iter().all(|hash| *hash == hashes[0]),
            "caches hashed the same id differently: {hashes:?}",
        );
    }

    #[test]
    fn clear_empties_an_empty_cache_safely() {
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn remove_missing_id_returns_none() {
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        assert!(cache.remove(ElementId::from_raw(99)).is_none());
    }

    #[test]
    fn touch_missing_id_returns_none() {
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        assert!(cache.touch(ElementId::from_raw(99), 0).is_none());
    }

    #[test]
    fn default_budget_is_64_mib() {
        let cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        assert_eq!(cache.budget_bytes, 64 * 1024 * 1024);
    }

    #[test]
    fn snapshot_byte_size_is_rgba8_product() {
        // Scalar-only snapshot: byte_size reads `snapshot_size` only,
        // so the handle payload is `()`.
        let snap = BoundaryRasterSnapshot {
            handles: (),
            snapshot_size: (256, 128),
            used_size: (250, 120),
            captured_frame: 0,
            last_used_frame: 0,
            origin: [-2.0, -2.0],
            rounded_rect_edges: false,
            capture_bounds: Rect::from_xywh(0.0, 0.0, 246.0, 116.0),
        };
        assert_eq!(snap.byte_size(), 256 * 128 * 4);
    }
}

#[cfg(test)]
mod snapshot_pixel_tests {
    //! A snapshot holds every whole physical pixel its body colours in the
    //! frame it was captured in, and is composited only a whole number of
    //! them away.

    use super::*;
    use crate::layout::{Point, Transform2D};
    use crate::render::primitives::PathCommand;
    use crate::style::{Color, Stroke};

    /// Bounds on the pixel grid are the snapshot's pixels as they are, with
    /// the pixels an antialiased edge colours past them on every side, and
    /// one more before them where the first of those is odd.
    #[test]
    fn bounds_on_whole_pixels_are_the_snapshot_s_pixels_and_their_edges() {
        assert_eq!(
            GEOMETRY_REACH_PX, 2.0,
            "a rounded rect's quad reaches farthest"
        );
        let bounds = Rect::from_xywh(10.0, 5.0, 40.0, 30.0);
        assert_eq!(snapshot_origin(bounds, 1.0), [8.0, 2.0]);
        assert_eq!(snapshot_size(bounds, 1.0), (44, 35));
        assert_eq!(snapshot_origin(bounds, 2.0), [18.0, 8.0]);
        assert_eq!(snapshot_size(bounds, 2.0), (84, 64));
    }

    /// Bounds between pixels reach the pixel either side: the snapshot
    /// begins at the pixel that holds their first corner moved out by
    /// [`GEOMETRY_REACH_PX`], or at the even pixel before it, and ends with
    /// the one that holds their last moved out as far. Their own length and
    /// that reach rounded up is one pixel short of that whenever both
    /// corners lie inside a pixel.
    #[test]
    fn bounds_between_pixels_take_every_pixel_they_reach() {
        // A stroke one pixel wide down x = 6: half a pixel either side.
        let stroke = Rect::from_xywh(5.5, 0.0, 1.0, 20.0);
        assert_eq!(snapshot_origin(stroke, 1.0), [2.0, -2.0]);
        assert_eq!(snapshot_size(stroke, 1.0), (7, 24));

        let quarter = Rect::from_xywh(60.25, 10.25, 20.0, 12.0);
        assert_eq!(snapshot_origin(quarter, 1.0), [58.0, 8.0]);
        assert_eq!(snapshot_size(quarter, 1.0), (25, 17));
        // At one and a half physical pixels: 90.375 to 120.375, and
        // 15.375 to 33.375.
        assert_eq!(snapshot_origin(quarter, 1.5), [88.0, 12.0]);
        assert_eq!(snapshot_size(quarter, 1.5), (35, 24));

        let left_of_the_origin = Rect::from_xywh(-3.5, -0.25, 2.0, 0.5);
        assert_eq!(snapshot_origin(left_of_the_origin, 1.0), [-6.0, -4.0]);
        assert_eq!(snapshot_size(left_of_the_origin, 1.0), (7, 7));
    }

    /// Bounds with no extent still hold the pixels an edge drawn there can
    /// colour.
    #[test]
    fn a_snapshot_of_bounds_with_no_extent_holds_their_edges() {
        let point = Rect::from_xywh(7.0, 3.0, 0.0, 0.0);
        assert_eq!(snapshot_origin(point, 1.0), [4.0, 0.0]);
        assert_eq!(snapshot_size(point, 1.0), (5, 5));
    }

    /// A path's bounds are its points'. What it draws reaches half its
    /// stroke's width past them with round joins and butt or round caps,
    /// √2 half widths with a square cap, and `miter_limit` widths with a
    /// miter join. Every other primitive's bounds take its stroke in.
    #[test]
    fn a_body_draws_past_its_paint_bounds_where_a_path_is_stroked() {
        let points = Rect::from_xywh(20.0, 10.0, 20.0, 12.0);
        let path = |stroke: Option<Stroke>| {
            let path = PathPrimitive::new(vec![
                PathCommand::MoveTo(Point::new(20.0, 10.0)),
                PathCommand::LineTo(Point::new(40.0, 10.0)),
                PathCommand::LineTo(Point::new(30.0, 22.0)),
            ]);
            match stroke {
                Some(stroke) => path.stroke(stroke),
                None => path.fill(Color::RED),
            }
        };
        let reach = |stroke: Option<Stroke>| {
            let path = path(stroke);
            let body = [Primitive::Path(path.clone())];
            let paint_bounds = body[0].bounds().expect("a path of points has bounds");
            assert_eq!(paint_bounds, points);
            let reach = path_stroke_reach(&path);
            let drawn = snapshot_bounds(&body, paint_bounds);
            let edges = |rect: Rect| [rect.left(), rect.top(), rect.right(), rect.bottom()];
            let want = [-reach, -reach, reach, reach];
            for ((drawn, points), want) in edges(drawn).into_iter().zip(edges(points)).zip(want) {
                assert!(
                    (drawn - points - want).abs() < 1e-4,
                    "{drawn:?} lies {reach} px out from the points' bounds {points:?}"
                );
            }
            reach
        };
        let stroke = Stroke::new(Color::RED, 3.0);
        assert_eq!(reach(None), 0.0, "a fill draws within its points");
        assert_eq!(
            reach(Some(stroke)),
            12.0,
            "a miter join, limited to 4 widths"
        );
        assert_eq!(
            reach(Some(Stroke {
                line_join: LineJoin::MiterClip,
                miter_limit: 2.0,
                ..stroke
            })),
            6.0
        );
        assert_eq!(
            reach(Some(Stroke {
                line_join: LineJoin::Round,
                line_cap: LineCap::Round,
                ..stroke
            })),
            1.5
        );
        assert_eq!(
            reach(Some(Stroke {
                line_join: LineJoin::Bevel,
                line_cap: LineCap::Square,
                ..stroke
            })),
            1.5 * std::f32::consts::SQRT_2
        );
        assert_eq!(
            reach(Some(Stroke {
                color: Color::TRANSPARENT,
                ..stroke
            })),
            0.0,
            "a stroke that draws nothing"
        );

        let line = Primitive::line(
            Point::new(20.0, 10.0),
            Point::new(40.0, 10.0),
            Stroke::new(Color::RED, 3.0),
        );
        let line_bounds = line.bounds().expect("a line has bounds");
        assert_eq!(line_bounds, Rect::from_xywh(18.5, 8.5, 23.0, 3.0));
        assert_eq!(
            snapshot_bounds(std::slice::from_ref(&line), line_bounds),
            line_bounds
        );
    }

    /// A snapshot is composited from its own first pixel where the body was
    /// captured, and that pixel moved by the body's move while the move is
    /// a whole number of physical pixels.
    #[test]
    fn a_snapshot_is_composited_a_whole_number_of_pixels_from_its_capture() {
        let captured = Rect::from_xywh(60.25, 10.25, 20.0, 12.0);
        assert_eq!(
            composite_origin(
                snapshot_origin(captured, 1.0),
                captured,
                captured,
                None,
                1.0,
                false
            ),
            Some([58.0, 8.0])
        );
        let moved = |dx: f32, dy: f32, scale: f32| {
            composite_origin(
                snapshot_origin(captured, scale),
                captured,
                captured.translate(dx, dy),
                Some(Transform2D::translate(dx, dy)),
                scale,
                false,
            )
        };
        assert_eq!(moved(30.0, 7.0, 1.0), Some([88.0, 15.0]));
        assert_eq!(moved(-70.0, -20.0, 1.0), Some([-12.0, -12.0]));
        // Half a logical pixel is a whole physical one at scale two, where
        // the snapshot begins at (118, 18).
        assert_eq!(moved(30.5, 0.0, 2.0), Some([179.0, 18.0]));
        // The snapshot's own first pixel is where it goes from, wherever
        // that lies.
        assert_eq!(
            composite_origin(
                [40.0, -5.0],
                captured,
                captured.translate(30.0, 7.0),
                Some(Transform2D::translate(30.0, 7.0)),
                1.0,
                false
            ),
            Some([70.0, 2.0])
        );
    }

    /// Any other move leaves no texel on a pixel, on either axis, however
    /// close to whole pixels it lies.
    #[test]
    fn a_snapshot_is_not_composited_between_pixels() {
        let captured = Rect::from_xywh(60.25, 10.25, 20.0, 12.0);
        let moved = |dx: f32, dy: f32, scale: f32| {
            composite_origin(
                snapshot_origin(captured, scale),
                captured,
                captured.translate(dx, dy),
                Some(Transform2D::translate(dx, dy)),
                scale,
                false,
            )
        };
        assert_eq!(moved(30.5, 7.0, 1.0), None);
        assert_eq!(moved(30.0, 7.25, 1.0), None);
        assert_eq!(moved(30.25, 0.0, 2.0), None);
        assert_eq!(moved(f32::NAN, 0.0, 1.0), None);
        let ten_tenths = (0..10).fold(0.0_f32, |sum, _| sum + 0.1);
        assert_eq!(ten_tenths, 1.000_000_1);
        assert_eq!(moved(30.0, ten_tenths, 1.0), None);
    }

    /// The bounds where the body stands are a rounded sum, so their corner
    /// can cross into the next pixel when the captured corner lies just
    /// short of one. The snapshot still goes a whole number of pixels from
    /// its own first one: placed by that corner, it would sit one pixel off
    /// and every pixel would show its neighbour's texel.
    #[test]
    fn a_snapshot_keeps_its_pixels_when_the_moved_corner_rounds_into_the_next() {
        let just_short_of_six = 5.999_999_5_f32;
        let captured = Rect::from_xywh(just_short_of_six, 0.0, 10.0, 10.0);
        let now = captured.translate(50.0, 0.0);
        let origin = snapshot_origin(captured, 1.0);
        assert_eq!(origin, [2.0, -2.0]);
        assert_eq!(
            snapshot_origin(now, 1.0),
            [54.0, -2.0],
            "the sum rounds the corner up into pixel 56, so a snapshot of \
             these bounds would begin at pixel 54"
        );
        assert_eq!(
            composite_origin(
                origin,
                captured,
                now,
                Some(Transform2D::translate(50.0, 0.0)),
                1.0,
                false
            ),
            Some([52.0, -2.0])
        );
    }

    /// A snapshot that holds a rounded rect's edge goes only an even number
    /// of physical pixels from where it was captured, on both axes: after an
    /// odd move on either axis there is no origin, and the caller replays
    /// the geometry.
    #[test]
    fn a_snapshot_of_a_rounded_rect_is_composited_only_after_an_even_move() {
        let captured = Rect::from_xywh(20.0, 10.0, 20.0, 10.0);
        let moved = |dx: f32, dy: f32, scale: f32| {
            composite_origin(
                snapshot_origin(captured, scale),
                captured,
                captured.translate(dx, dy),
                Some(Transform2D::translate(dx, dy)),
                scale,
                true,
            )
        };
        assert_eq!(moved(0.0, 0.0, 1.0), Some([18.0, 8.0]));
        assert_eq!(moved(30.0, 8.0, 1.0), Some([48.0, 16.0]));
        assert_eq!(moved(-30.0, -8.0, 1.0), Some([-12.0, 0.0]));
        assert_eq!(moved(30.0, 7.0, 1.0), None);
        assert_eq!(moved(31.0, 8.0, 1.0), None);
        assert_eq!(moved(-31.0, -7.0, 1.0), None);
        // Half a logical pixel is one physical pixel at scale two, where the
        // snapshot begins at (38, 18).
        assert_eq!(moved(0.5, 0.0, 2.0), None);
        assert_eq!(moved(1.0, 0.5, 2.0), None);
        assert_eq!(moved(1.0, 1.5, 2.0), None);
        assert_eq!(moved(1.0, -1.0, 2.0), Some([40.0, 16.0]));
        // The move is counted in physical pixels at every scale. At one and
        // a half, two logical pixels are three physical ones and four are
        // six; the snapshot begins at (28, 12).
        assert_eq!(moved(2.0, 0.0, 1.5), None);
        assert_eq!(moved(0.0, -2.0, 1.5), None);
        assert_eq!(moved(4.0, -4.0, 1.5), Some([34.0, 6.0]));
        // At three, an odd logical move is an odd physical one; the
        // snapshot begins at (58, 28).
        assert_eq!(moved(1.0, 0.0, 3.0), None);
        assert_eq!(moved(2.0, -1.0, 3.0), None);
        assert_eq!(moved(2.0, -2.0, 3.0), Some([64.0, 22.0]));
    }
}

#[cfg(test)]
mod boundary_cache_promotion_tests {
    //! Promotion-bookkeeping tests at the `BoundaryGeometryCache` /
    //! `BoundaryRasterCache` state level. These exercise the
    //! transitions wired by B5 without requiring a live wgpu Device.
    //! Real-GPU LRU + Drop coverage lives in
    //! `boundary_raster_cache::gpu_backed_tests`; the actual capture
    //! pass + composite dispatch are exercised through the
    //! existing `kui-test` pixel harness when needed.

    use crate::layout::{Rect, Size, Transform2D};
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;

    use super::super::boundary_cache::{BoundaryGeometryCache, CacheVersion};
    use super::super::boundary_slice::apply_paint_bounds_drift_for_test;

    fn make_version() -> CacheVersion {
        CacheVersion::new(Size::new(1024.0, 768.0), 2.0, 7)
    }

    #[test]
    fn consecutive_cache_hits_saturates_at_promotion_threshold() {
        let mut entry = BoundaryGeometryCache::new(make_version(), 0);
        for _ in 0..(u16::from(PROMOTION_THRESHOLD) + 5) {
            entry.consecutive_cache_hits = entry
                .consecutive_cache_hits
                .saturating_add(1)
                .min(PROMOTION_THRESHOLD);
        }
        assert_eq!(
            entry.consecutive_cache_hits, PROMOTION_THRESHOLD,
            "counter must saturate at PROMOTION_THRESHOLD, never overflow past it",
        );
    }

    #[test]
    fn fresh_entry_starts_unpromoted_with_zero_counter() {
        let entry = BoundaryGeometryCache::new(make_version(), 42);
        assert_eq!(entry.consecutive_cache_hits, 0);
        assert!(!entry.raster_promoted);
        assert!(entry.paint_bounds.is_none());
        assert_eq!(entry.last_used_frame, 42);
    }

    /// An entry at the promotion threshold with a raster snapshot, whose
    /// body sits at `bounds` and has not moved from there.
    fn promoted_entry(bounds: Rect) -> BoundaryGeometryCache {
        let mut entry = BoundaryGeometryCache::new(make_version(), 0);
        entry.consecutive_cache_hits = PROMOTION_THRESHOLD;
        entry.raster_promoted = true;
        entry.captured_paint_bounds = Some(bounds);
        entry.paint_bounds = Some(bounds);
        entry
    }

    #[test]
    fn another_body_resets_counter_and_clears_promoted_flag() {
        // A hit whose body sits elsewhere, and is of another size too,
        // shows another body: a promoted snapshot is not a picture of it.
        let mut entry = promoted_entry(Rect::from_xywh(10.0, 10.0, 100.0, 50.0));

        let other = Rect::from_xywh(20.0, 20.0, 100.0, 80.0);
        let demote = apply_paint_bounds_drift_for_test(&mut entry, Some(other), None);

        assert!(demote, "a snapshot of another body must be demoted");
        assert_eq!(entry.consecutive_cache_hits, 0);
        assert!(!entry.raster_promoted);
        assert_eq!(entry.captured_paint_bounds, Some(other));
        assert_eq!(entry.paint_bounds, Some(other));
    }

    /// Two bodies of one capture can be equally large: a clip that jumps
    /// from one of two same-sized children to the other. The body under
    /// the clip sits elsewhere, with no `replay_delta` to have moved it
    /// there, so it is another body. Its bounds changing by a translation
    /// used to pass for a move, and the first child's snapshot was
    /// composited where the second one stands.
    #[test]
    fn another_body_of_the_same_size_is_not_a_body_that_moved() {
        let mut entry = promoted_entry(Rect::from_xywh(0.0, 0.0, 40.0, 40.0));

        let other = Rect::from_xywh(100.0, 0.0, 40.0, 40.0);
        let demote = apply_paint_bounds_drift_for_test(&mut entry, Some(other), None);

        assert!(demote, "the snapshot is a picture of the other body");
        assert_eq!(entry.consecutive_cache_hits, 0);
        assert!(!entry.raster_promoted);
        assert_eq!(entry.captured_paint_bounds, Some(other));
        assert_eq!(entry.paint_bounds, Some(other));
    }

    /// The same, under a `replay_delta`: the delta moves the body, and it
    /// does not make another body the one before.
    #[test]
    fn another_body_under_a_replay_delta_is_still_another_body() {
        let mut entry = promoted_entry(Rect::from_xywh(0.0, 0.0, 40.0, 40.0));

        let other = Rect::from_xywh(100.0, 0.0, 40.0, 40.0);
        let back = Transform2D::translate(-100.0, 0.0);
        let demote = apply_paint_bounds_drift_for_test(&mut entry, Some(other), Some(back));

        assert!(
            demote,
            "moved onto the place of the body before, it is not that body"
        );
        assert_eq!(entry.consecutive_cache_hits, 0);
        assert!(!entry.raster_promoted);
        assert_eq!(entry.captured_paint_bounds, Some(other));
        assert_eq!(
            entry.paint_bounds,
            Some(Rect::from_xywh(0.0, 0.0, 40.0, 40.0))
        );
    }

    /// C1 Phase 4: a body moved by a `replay_delta` must NOT demote the
    /// snapshot. Under animated outer transforms the boundary's current
    /// bounds shift each frame; demoting per-frame would prevent the
    /// snapshot from ever stabilising.
    #[test]
    fn translate_only_drift_keeps_promoted_and_counter() {
        let captured = Rect::from_xywh(10.0, 10.0, 100.0, 50.0);
        let mut entry = promoted_entry(captured);

        // The boundary has moved by +30/+15; its body sits where it sat.
        let demote = apply_paint_bounds_drift_for_test(
            &mut entry,
            Some(captured),
            Some(Transform2D::translate(30.0, 15.0)),
        );

        assert!(
            !demote,
            "translate-only drift must NOT demote — snapshot's texture is still valid",
        );
        assert_eq!(
            entry.consecutive_cache_hits, PROMOTION_THRESHOLD,
            "promotion counter must stay saturated through translate-only drift",
        );
        assert!(
            entry.raster_promoted,
            "raster_promoted must stay true through translate-only drift",
        );
        assert_eq!(
            entry.paint_bounds,
            Some(Rect::from_xywh(40.0, 25.0, 100.0, 50.0)),
            "paint_bounds must refresh to current so the composite quad lands at \
             the new world position",
        );
        assert_eq!(
            entry.captured_paint_bounds,
            Some(captured),
            "the body sits where it sat: that is what makes it the same body",
        );
    }

    /// A boundary that moves back to where it was captured is a hit with
    /// no `replay_delta` at all, of the same body: its current bounds
    /// change, and the snapshot stays.
    #[test]
    fn a_move_back_to_the_capture_position_keeps_promoted_and_counter() {
        let captured = Rect::from_xywh(10.0, 10.0, 100.0, 50.0);
        let mut entry = promoted_entry(captured);
        let away = Some(Transform2D::translate(30.0, 15.0));
        assert!(!apply_paint_bounds_drift_for_test(
            &mut entry,
            Some(captured),
            away
        ));
        assert_ne!(entry.paint_bounds, Some(captured));

        let demote = apply_paint_bounds_drift_for_test(&mut entry, Some(captured), None);

        assert!(!demote);
        assert_eq!(entry.consecutive_cache_hits, PROMOTION_THRESHOLD);
        assert!(entry.raster_promoted);
        assert_eq!(entry.paint_bounds, Some(captured));
        assert_eq!(entry.captured_paint_bounds, Some(captured));
    }

    /// Identity case: no drift at all (bounds match exactly) is a
    /// no-op; the promoted snapshot remains valid.
    #[test]
    fn unchanged_bounds_keep_promoted_and_counter() {
        let bounds = Rect::from_xywh(10.0, 10.0, 100.0, 50.0);
        let mut entry = promoted_entry(bounds);

        let demote = apply_paint_bounds_drift_for_test(&mut entry, Some(bounds), None);

        assert!(!demote);
        assert_eq!(entry.consecutive_cache_hits, PROMOTION_THRESHOLD);
        assert!(entry.raster_promoted);
        assert_eq!(entry.paint_bounds, Some(bounds));
        assert_eq!(entry.captured_paint_bounds, Some(bounds));
    }

    /// An entry whose population could not measure its body has no
    /// bounds. A hit that can gives it its first: there is no snapshot to
    /// demote.
    #[test]
    fn first_observation_populates_paint_bounds_without_demote() {
        let mut entry = BoundaryGeometryCache::new(make_version(), 0);
        entry.paint_bounds = None;

        let new_bounds = Rect::from_xywh(0.0, 0.0, 50.0, 25.0);
        let demote = apply_paint_bounds_drift_for_test(&mut entry, Some(new_bounds), None);

        assert!(!demote);
        assert_eq!(entry.paint_bounds, Some(new_bounds));
        assert_eq!(entry.captured_paint_bounds, Some(new_bounds));
    }

    /// A body whose bounds cannot be measured cannot be known for the
    /// body a snapshot was made from, so it is another body.
    #[test]
    fn a_body_without_bounds_is_another_body() {
        let mut entry = promoted_entry(Rect::from_xywh(10.0, 10.0, 100.0, 50.0));

        let demote = apply_paint_bounds_drift_for_test(&mut entry, None, None);

        assert!(demote);
        assert_eq!(entry.consecutive_cache_hits, 0);
        assert!(!entry.raster_promoted);
        assert_eq!(entry.captured_paint_bounds, None);
        assert_eq!(entry.paint_bounds, None);
    }

    /// A boundary found too large for a snapshot is not measured again
    /// while its body stays the one it was, moved or not. Another body is
    /// measured when it reaches the threshold again: it may fit.
    #[test]
    fn another_body_is_measured_for_a_snapshot_again() {
        let captured = Rect::from_xywh(0.0, 0.0, 5000.0, 40.0);
        let mut entry = BoundaryGeometryCache::new(make_version(), 0);
        entry.consecutive_cache_hits = PROMOTION_THRESHOLD;
        entry.too_large_for_a_snapshot = true;
        entry.captured_paint_bounds = Some(captured);
        entry.paint_bounds = Some(captured);

        let away = Some(Transform2D::translate(30.0, 0.0));
        assert!(!apply_paint_bounds_drift_for_test(
            &mut entry,
            Some(captured),
            away
        ));
        assert!(entry.too_large_for_a_snapshot, "the same body, moved");
        assert!(!apply_paint_bounds_drift_for_test(
            &mut entry,
            Some(captured),
            None
        ));
        assert!(entry.too_large_for_a_snapshot, "the same body, moved back");

        let other = Rect::from_xywh(100.0, 0.0, 40.0, 40.0);
        assert!(!apply_paint_bounds_drift_for_test(
            &mut entry,
            Some(other),
            None
        ));
        assert!(!entry.too_large_for_a_snapshot, "another body");
        assert_eq!(entry.consecutive_cache_hits, 0);
    }

    /// Another body on an *unpromoted* boundary still resets the
    /// counter (so a churning boundary never reaches promotion) but
    /// does not request demotion (there's nothing to demote).
    #[test]
    fn another_body_on_unpromoted_resets_counter_no_demote() {
        let mut entry = BoundaryGeometryCache::new(make_version(), 0);
        entry.consecutive_cache_hits = 2;
        entry.raster_promoted = false;
        let bounds = Rect::from_xywh(10.0, 10.0, 100.0, 50.0);
        entry.captured_paint_bounds = Some(bounds);
        entry.paint_bounds = Some(bounds);

        let new_bounds = Rect::from_xywh(10.0, 10.0, 200.0, 50.0);
        let demote = apply_paint_bounds_drift_for_test(&mut entry, Some(new_bounds), None);

        assert!(
            !demote,
            "no snapshot to demote — caller must not enqueue a removal",
        );
        assert_eq!(entry.consecutive_cache_hits, 0);
        assert!(!entry.raster_promoted);
    }

    /// Wave 1 Phase 6.5: walk an animated boundary through
    /// `PROMOTION_THRESHOLD` consecutive translate-only cache-hit
    /// frames and assert the counter saturates correctly (the
    /// pre-condition the renderer needs before flipping
    /// `raster_promoted = true` and enqueueing the capture job).
    ///
    /// This is the "happy-path scripted version" of the diagnostic
    /// session that revealed today's pipeline already promotes
    /// animated boundaries (Phase 6.3+6.4 commit message). It
    /// institutionalises the proof so a future change that breaks the
    /// translate-only drift detection fails noisily here instead of
    /// silently regressing the steady-state perf.
    #[test]
    fn animated_boundary_reaches_promotion_within_threshold_frames() {
        let mut entry = BoundaryGeometryCache::new(make_version(), 0);
        // Frame 0: cache miss (snapshot path); the renderer would
        // insert a fresh entry with counter=0 and the bounds its body
        // was captured at. We start from that state.
        assert_eq!(entry.consecutive_cache_hits, 0);
        assert!(!entry.raster_promoted);
        let base = Rect::from_xywh(10.0, 10.0, 100.0, 50.0);
        entry.captured_paint_bounds = Some(base);
        entry.paint_bounds = Some(base);

        // Frames 1..=PROMOTION_THRESHOLD: each is a cache-hit of the
        // same body under a translate-only `replay_delta` (the boundary
        // moves 1px along x per frame). The renderer's
        // `handle_cache_hit_bookkeeping` does two things per frame:
        //   1. Increment counter (saturating at PROMOTION_THRESHOLD).
        //   2. Refresh paint_bounds via apply_paint_bounds_drift.
        // We replicate that here and assert the invariants.
        for frame in 1..=u16::from(PROMOTION_THRESHOLD) {
            entry.consecutive_cache_hits = entry
                .consecutive_cache_hits
                .saturating_add(1)
                .min(PROMOTION_THRESHOLD);
            let demote = apply_paint_bounds_drift_for_test(
                &mut entry,
                Some(base),
                Some(Transform2D::translate(f32::from(frame), 0.0)),
            );
            assert!(
                !demote,
                "frame {frame}: translate-only drift must NEVER demote — that's the \
                 invariant Phase 6's perf win depends on",
            );
            assert_eq!(
                entry.consecutive_cache_hits,
                frame.min(u16::from(PROMOTION_THRESHOLD)) as u8,
                "counter must increment by 1 per cache-hit frame until threshold",
            );
            assert_eq!(
                entry.paint_bounds,
                Some(Rect::from_xywh(10.0 + f32::from(frame), 10.0, 100.0, 50.0)),
                "paint_bounds must track current — that's what feeds the composite \
                 quad's dest_rect post-promotion",
            );
        }

        // At threshold, the renderer enqueues the capture job. The
        // capture's success flips `raster_promoted = true` (handled
        // elsewhere; not modelled here). What matters for *this* test
        // is that the threshold condition is satisfied.
        assert_eq!(
            entry.consecutive_cache_hits, PROMOTION_THRESHOLD,
            "counter must reach PROMOTION_THRESHOLD within \
             PROMOTION_THRESHOLD frames of translate-only cache hits",
        );

        // One more frame: counter saturates, paint_bounds keeps
        // tracking. This models the post-promotion steady-state where
        // every frame emits one RasterCacheComposite quad.
        let next = f32::from(PROMOTION_THRESHOLD) + 1.0;
        entry.consecutive_cache_hits = entry
            .consecutive_cache_hits
            .saturating_add(1)
            .min(PROMOTION_THRESHOLD);
        let demote = apply_paint_bounds_drift_for_test(
            &mut entry,
            Some(base),
            Some(Transform2D::translate(next, 0.0)),
        );
        assert!(!demote);
        assert_eq!(
            entry.consecutive_cache_hits, PROMOTION_THRESHOLD,
            "counter must saturate at PROMOTION_THRESHOLD on subsequent cache hits",
        );
        assert_eq!(
            entry.paint_bounds,
            Some(Rect::from_xywh(10.0 + next, 10.0, 100.0, 50.0))
        );
        assert_eq!(entry.captured_paint_bounds, Some(base));
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    /// Construct a handle-free snapshot. The budget / LRU logic reads
    /// only the scalar bookkeeping fields, so these tests run the
    /// production code paths with `handles: ()` and no GPU device.
    ///
    /// (Audit J4: the previous version fabricated `Arc<Texture>` /
    /// `Arc<TextureView>` / `Arc<BindGroup>` from leaked `MaybeUninit`
    /// boxes via `Arc::from_raw` on pointers that never came from
    /// `Arc::into_raw` — no `ArcInner` header existed, which is
    /// undefined behavior on any refcount touch and rejected by Miri.
    /// Splitting the GPU payload out of the snapshot removed the need
    /// for any unsafe here.)
    fn scalar_snapshot(
        width: u32,
        height: u32,
        last_used_frame: u64,
    ) -> BoundaryRasterSnapshot<()> {
        BoundaryRasterSnapshot {
            handles: (),
            snapshot_size: (width, height),
            used_size: (width, height),
            captured_frame: last_used_frame,
            last_used_frame,
            origin: [0.0, 0.0],
            rounded_rect_edges: false,
            capture_bounds: crate::layout::Rect::from_xywh(0.0, 0.0, width as f32, height as f32),
        }
    }

    #[test]
    fn insert_under_budget_keeps_all_entries() {
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        // Three small snapshots well under 64 MiB.
        for i in 0..3 {
            let snap = scalar_snapshot(64, 64, i);
            cache.insert(crate::interaction::ElementId::from_raw(i), snap);
        }
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn touch_returns_some_for_present_id() {
        // touch on a present id bumps last_used and returns the
        // snapshot. With the under-budget test we already cover
        // insert + contains; this exercises touch's mutation path.
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        let id = crate::interaction::ElementId::from_raw(7);
        cache.insert(id, scalar_snapshot(32, 32, 10));
        // Verify under-budget so no eviction happens.
        assert!(cache.contains(id));
        let touched = cache.touch(id, 200);
        assert!(touched.is_some());
        assert_eq!(touched.unwrap().last_used_frame, 200);
    }

    #[test]
    fn clear_evicts_all_entries() {
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        for i in 0..5 {
            cache.insert(
                crate::interaction::ElementId::from_raw(i),
                scalar_snapshot(32, 32, i),
            );
        }
        assert_eq!(cache.len(), 5);
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    // LRU-eviction behaviour at the scalar level. These were
    // previously possible only in `gpu_backed_tests` (the leaked
    // fakes couldn't survive `enforce_budget`'s automatic Drop);
    // with `H = ()` the eviction paths run device-free. The
    // GPU-backed twins below additionally prove the evicted
    // snapshots release their real `Arc<Texture>` handles.

    #[test]
    fn insert_over_budget_evicts_oldest_first() {
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        // Three 64×64 snapshots = 49 152 bytes total; budget at
        // 32 KiB forces eviction of one entry on the third insert.
        cache.set_budget_bytes_for_test(32 * 1024);

        cache.insert(ElementId::from_raw(0), scalar_snapshot(64, 64, 10));
        cache.insert(ElementId::from_raw(1), scalar_snapshot(64, 64, 20));
        cache.insert(ElementId::from_raw(2), scalar_snapshot(64, 64, 30));

        assert!(
            !cache.contains(ElementId::from_raw(0)),
            "oldest entry (frame 10) must be evicted under budget pressure",
        );
        assert!(cache.contains(ElementId::from_raw(1)));
        assert!(cache.contains(ElementId::from_raw(2)));
        assert!(cache.total_bytes() <= 32 * 1024);
    }

    #[test]
    fn touch_updates_last_used_frame_and_affects_eviction_order() {
        let mut cache: BoundaryRasterCache<()> = BoundaryRasterCache::new();
        cache.set_budget_bytes_for_test(32 * 1024);

        cache.insert(ElementId::from_raw(0), scalar_snapshot(64, 64, 10));
        cache.insert(ElementId::from_raw(1), scalar_snapshot(64, 64, 20));
        // Touch id 0 so it's no longer the oldest.
        assert!(cache.touch(ElementId::from_raw(0), 100).is_some());

        // Insert id 2 — eviction should drop id 1 (now oldest at
        // frame 20) instead of id 0 (refreshed to frame 100).
        cache.insert(ElementId::from_raw(2), scalar_snapshot(64, 64, 30));

        assert!(
            cache.contains(ElementId::from_raw(0)),
            "id 0 was touched to frame 100 — must survive eviction",
        );
        assert!(
            !cache.contains(ElementId::from_raw(1)),
            "id 1 (frame 20) is now the oldest — must be evicted",
        );
        assert!(cache.contains(ElementId::from_raw(2)));
    }
}

#[cfg(test)]
mod gpu_backed_tests {
    //! GPU-backed eviction + Drop tests. These use a real
    //! `wgpu::Device` via `TestGpuFixture` so the snapshots'
    //! `Arc<Texture>` / `Arc<TextureView>` / `Arc<BindGroup>` carry
    //! genuine FFI handles, proving eviction / removal / clear release
    //! the GPU resources (Drop runs to refcount zero). The bookkeeping
    //! logic itself is covered device-free in `budget_tests` via
    //! `BoundaryRasterCache<()>`.
    //!
    //! Each test calls `TestGpuFixture::try_new()` and returns early
    //! (test passes) when no adapter is available, so CI hosts
    //! without GPU access just skip the GPU layer instead of failing.
    //! The non-GPU bookkeeping is already covered by the modules
    //! above.
    use super::super::test_gpu_fixture::TestGpuFixture;
    use super::*;
    use crate::interaction::ElementId;

    #[test]
    fn insert_over_budget_evicts_oldest_first() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut cache = BoundaryRasterCache::new();
        // Three 64×64 snapshots = 49 152 bytes total; budget at
        // 32 KiB forces eviction of one entry on the third insert.
        cache.set_budget_bytes_for_test(32 * 1024);

        // Insert oldest → newest. Each 64×64 RGBA8 = 16 384 bytes.
        // After insert 0: total=16 384, under budget. No eviction.
        // After insert 1: total=32 768, == budget. No eviction.
        // After insert 2: total=49 152, over budget → evict id 0
        //                 (lowest last_used_frame) until under budget.
        cache.insert(ElementId::from_raw(0), fx.make_snapshot(64, 64, 10));
        cache.insert(ElementId::from_raw(1), fx.make_snapshot(64, 64, 20));
        cache.insert(ElementId::from_raw(2), fx.make_snapshot(64, 64, 30));

        assert!(
            !cache.contains(ElementId::from_raw(0)),
            "oldest entry (frame 10) must be evicted under budget pressure",
        );
        assert!(cache.contains(ElementId::from_raw(1)));
        assert!(cache.contains(ElementId::from_raw(2)));
        assert!(cache.total_bytes() <= 32 * 1024);
    }

    #[test]
    fn touch_updates_last_used_frame_and_affects_eviction_order() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut cache = BoundaryRasterCache::new();
        cache.set_budget_bytes_for_test(32 * 1024);

        cache.insert(ElementId::from_raw(0), fx.make_snapshot(64, 64, 10));
        cache.insert(ElementId::from_raw(1), fx.make_snapshot(64, 64, 20));
        // Touch id 0 so it's no longer the oldest.
        let touched = cache.touch(ElementId::from_raw(0), 100);
        assert!(touched.is_some());
        assert_eq!(touched.unwrap().last_used_frame, 100);

        // Now insert id 2 — eviction should drop id 1 (now oldest at
        // frame 20) instead of id 0 (refreshed to frame 100).
        cache.insert(ElementId::from_raw(2), fx.make_snapshot(64, 64, 30));

        assert!(
            cache.contains(ElementId::from_raw(0)),
            "id 0 was touched to frame 100 — must survive eviction",
        );
        assert!(
            !cache.contains(ElementId::from_raw(1)),
            "id 1 (frame 20) is now the oldest — must be evicted",
        );
        assert!(cache.contains(ElementId::from_raw(2)));
    }

    #[test]
    fn snapshot_drops_cleanly_on_remove() {
        // Verifies the production Drop path: a real Arc<Texture>
        // released through `remove` runs its Drop without leaks or
        // panics. The cache scope ensures the Arc count drops to
        // zero by the end of the test.
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut cache = BoundaryRasterCache::new();
        let id = ElementId::from_raw(42);
        cache.insert(id, fx.make_snapshot(128, 128, 5));
        let snap = cache.remove(id).expect("snapshot was just inserted");
        assert_eq!(snap.snapshot_size, (128, 128));
        // Snapshot drops here — Drop on Arc<Texture> / Arc<TextureView>
        // / Arc<BindGroup> must run cleanly.
    }

    #[test]
    fn snapshot_drops_cleanly_on_clear() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut cache = BoundaryRasterCache::new();
        for i in 0..5 {
            cache.insert(ElementId::from_raw(i), fx.make_snapshot(64, 64, i));
        }
        assert_eq!(cache.len(), 5);
        cache.clear();
        assert_eq!(cache.len(), 0);
        // All five snapshots drop during clear(); no SIGTRAP, no leak.
    }

    #[test]
    fn enforce_budget_drops_evicted_snapshot_arcs() {
        // Track Arc strong_count on the *inserted* snapshot so we
        // can prove eviction actually released the GPU resource (not
        // just removed it from the HashMap).
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut cache = BoundaryRasterCache::new();
        cache.set_budget_bytes_for_test(20 * 1024);

        let victim = fx.make_snapshot(64, 64, 1);
        let victim_texture = Arc::clone(&victim.handles.texture);
        cache.insert(ElementId::from_raw(0), victim);
        // The cache holds one Arc; we hold one. strong_count = 2.
        assert_eq!(Arc::strong_count(&victim_texture), 2);

        // Force eviction by inserting a second 64×64 (total 32 KiB > 20 KiB budget).
        cache.insert(ElementId::from_raw(1), fx.make_snapshot(64, 64, 2));
        assert!(!cache.contains(ElementId::from_raw(0)));

        // After eviction the cache no longer references the victim
        // texture — only the local `victim_texture` clone keeps it
        // alive. strong_count drops to 1, proving the Drop path ran.
        assert_eq!(
            Arc::strong_count(&victim_texture),
            1,
            "evicted snapshot must release its texture Arc",
        );
    }

    #[test]
    fn budget_bytes_default_unchanged_by_test_setter() {
        // Sanity: the test-only setter is opt-in. A freshly
        // constructed cache still uses the production default.
        let cache: BoundaryRasterCache = BoundaryRasterCache::new();
        assert_eq!(
            cache.budget_bytes,
            BoundaryRasterCache::<BoundaryGpuHandles>::DEFAULT_BUDGET_MB * 1024 * 1024,
        );
    }
}
