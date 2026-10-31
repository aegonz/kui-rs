//! Main render entry point and sub-pass runners (main pass, scissor batching, backdrop-blur composite).

//! Unified tessellation-based GPU renderer.
//!
//! This renderer converts all primitives (rectangles, circles, lines, text) into
//! triangles with a unified vertex format, then renders them in ordered scissor
//! batches. This fixes z-ordering issues between different primitive types that
//! occur with the multi-pipeline approach while keeping clipping on the GPU
//! scissor path instead of in the fragment shader.
//!
//! # Architecture
//!
//! ```text
//! Primitives → Tessellation → Unified Vertex Buffer → Ordered Scissor Batches
//! ```
//!
//! All geometry uses the same shader and samples from a unified texture atlas:
//! - Solid colors: UV points to white pixel region
//! - Text glyphs: UV points to rasterized glyph in atlas

use std::borrow::Cow;

use wgpu::{CommandEncoder, TextureView};

use crate::layout::{Rect, Size};

use super::super::line_aa::LINE_AA_INV_LUT_RANGE_HALF;
use super::super::types::{
    BlurUniforms, LineAAUniforms, LineAAVertex, PathAAVertex, RoundedRectVertex,
    ShaderEngineUniforms, UnifiedVertex, Uniforms,
};
use crate::metrics::metrics;
use crate::render::{BoundarySlice, Primitive, PrimitiveSource};

use super::batch_sort::{self, BatchKind, ClipShape, DrawBatch as BatchSortBatch, PipelineTier};
use super::boundary_cache::CacheVersion;
use super::draw_order;
use super::jobs::full_screen_blur_uniforms;
use super::occlusion;
use super::scratch_textures::ScratchTexture;
use super::support::{ClipScissor, DrawBatch, GeometryPipeline, ScissorRect, physical_clip};
use super::uniform_ring::{UniformLayout, UniformSlot};
use super::upload_cache;
use super::{
    BackdropBlurJob, BlurOutput, BoundPipeline, BufferSource, PipelineKind, PipelineVariant,
    ShaderEffectOutput, StaticGraphicOutput, UnifiedRenderer, pixel_x_to_ndc, pixel_y_to_ndc,
};

/// Per-frame ownership of the scratch CPU buffers that `render()`
/// tessellates into. Taken out of `UnifiedRenderer` at the top of
/// `render` so helper methods can take `&mut self` without conflicting
/// with the borrow of the scratch vectors; returned at the end via
/// [`UnifiedRenderer::return_scratch_buffers`] which also runs the
/// shrink-window update.
struct FrameScratch {
    vertices: Vec<UnifiedVertex>,
    rounded_rect_vertices: Vec<RoundedRectVertex>,
    line_aa_vertices: Vec<LineAAVertex>,
    path_aa_vertices: Vec<PathAAVertex>,
    indices: Vec<u32>,
    batches: Vec<DrawBatch>,
}

/// Pipeline + buffer-source binding state carried across one
/// `fill_main_pass` invocation. The dispatch helpers compare against
/// `state.pipeline` / `state.source` to skip redundant `set_pipeline` /
/// `set_vertex_buffer` calls, and bind every slot-0 uniform through
/// `state.uniforms`, which skips a repeated one.
struct PassDrawState<'a> {
    pipeline: Option<BoundPipeline>,
    /// Currently-bound buffer source. Also keys the index-buffer
    /// binding (audit E9): the index buffer depends only on the
    /// source (dynamic vs boundary) — unlike pipelines + vertex
    /// buffers, which rebind per pipeline transition — so it is bound
    /// exactly on source transitions via
    /// [`Self::needs_index_rebind`].
    source: Option<BufferSource>,
    /// The uniform override most recently bound by a geometry dispatch
    /// of either source (Wave 1 Phase 6 follow-up): a
    /// `DrawBatch::BoundaryGeometry` replay, or the `DrawBatch::Geometry`
    /// of a boundary slice drawn uncached. Used to skip a rebind when
    /// consecutive batches share the same override (typical case: many
    /// segments of one animated boundary).
    boundary_uniform_override: BoundaryOverrideState,
    /// Running per-pass draw-call counter, flushed to the global
    /// `render_draw_calls` metric once after the pass finishes. Local
    /// accumulation keeps the per-draw hot path out of the atomic
    /// counter — on a 3K-draw frame, the per-`fetch_add` cost adds up.
    draw_calls: u64,
    /// The pass's effect composite draws (blur-job and shader-effect
    /// composites), one per damage scissor each composite meets.
    /// `fill_main_pass` is `&self`, so it returns this count and its
    /// caller adds it to the frame's work.
    effect_composites: u64,
    /// The uniform group the pass has bound at slot 0.
    uniforms: SlotZeroUniforms<'a>,
}

impl PassDrawState<'_> {
    /// True when switching to `source` requires (re)binding that
    /// source's index buffer — i.e. the bound source is different (or
    /// nothing is bound yet). Pipeline transitions within one source
    /// keep the index buffer untouched (audit E9: the previous code
    /// re-bound it on every pipeline transition, plus once at pass
    /// entry).
    fn needs_index_rebind(&self, source: BufferSource) -> bool {
        self.source != Some(source)
    }
}

/// Tri-state tracking the currently-bound boundary uniform override.
/// See [`PassDrawState::boundary_uniform_override`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundaryOverrideState {
    /// No geometry draw has been issued in this pass yet — the next
    /// geometry batch must rebind unconditionally.
    Unknown,
    /// The frame-global default uniforms (origin_offset = 0) are
    /// currently bound.
    Default,
    /// An override at the given scratch index is currently bound.
    Override(u32),
}

impl BoundaryOverrideState {
    /// Compare against the next batch's requested override; returns
    /// `true` iff the bind groups currently set already match.
    fn matches(self, requested: Option<u32>) -> bool {
        match (self, requested) {
            (Self::Default, None) => true,
            (Self::Override(a), Some(b)) => a == b,
            _ => false,
        }
    }

    fn from_requested(requested: Option<u32>) -> Self {
        match requested {
            None => Self::Default,
            Some(idx) => Self::Override(idx),
        }
    }
}

/// The uniform group, and its dynamic offset, that a pass has bound at
/// slot 0, where every pass binds a uniform.
///
/// wgpu records every bind that passes a dynamic offset, even one that
/// repeats what is bound, then validates it and binds it again on the
/// backend when the pass ends. A pass that switches between geometry
/// pipelines sharing one uniform group would pay that on every switch.
/// [`Self::bind`] skips the repeat. wgpu keeps a bound group and its
/// offset across a pipeline switch, and binds them again itself where the
/// new pipeline's layout needs it, so a skipped repeat changes nothing the
/// pass draws. That holds while every slot-0 bind of a pass goes through
/// one value, made empty when the pass begins.
#[derive(Default)]
pub(super) struct SlotZeroUniforms<'a>(Option<(&'a wgpu::BindGroup, u32)>);

impl<'a> SlotZeroUniforms<'a> {
    /// Binds the uniform `group` at slot 0, at dynamic offset `offset`,
    /// unless the pass has that group bound there at that offset already.
    pub(super) fn bind(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        group: &'a wgpu::BindGroup,
        offset: u32,
    ) {
        if self
            .0
            .is_some_and(|(bound, at)| std::ptr::eq(bound, group) && at == offset)
        {
            return;
        }
        self.0 = Some((group, offset));
        bind_uniforms(pass, 0, group, offset);
    }
}

/// Binds the uniform `group` at `index`, at its one dynamic offset. Every
/// uniform bind the renderer encodes goes through here.
pub(super) fn bind_uniforms(
    pass: &mut wgpu::RenderPass<'_>,
    index: u32,
    group: &wgpu::BindGroup,
    offset: u32,
) {
    pass.set_bind_group(index, group, &[offset]);
    #[cfg(test)]
    UNIFORM_BINDS.with(|binds| binds.set(binds.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// The uniform binds this thread has encoded, through [`bind_uniforms`].
    static UNIFORM_BINDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The uniform binds the calling thread has encoded so far. A test reads it
/// before and after a frame it renders on its own thread, so tests drawing
/// in parallel do not see each other's binds.
#[cfg(test)]
pub(super) fn uniform_binds() -> u64 {
    UNIFORM_BINDS.with(std::cell::Cell::get)
}

/// Scissor context shared by every dispatch site of one main-pass
/// segment (audit C-020 regression): the pass-wide fallback scissor,
/// the sparse-damage filter, and the actual attachment extent every
/// emitted scissor must stay inside.
///
/// `full` (and every batch scissor) is built against the LOGICAL
/// viewport at tessellation time, which is not guaranteed to match
/// the attachment the pass encodes against — retained scissors can
/// replay across a resize, and wrapper clips legitimately extend past
/// the fold. `run_for_scissors` intersects with `target` at the choke
/// point so an out-of-bounds scissor can never reach
/// `set_scissor_rect` (wgpu validation would reject the WHOLE command
/// buffer at submit — a black frame).
#[derive(Clone, Copy)]
pub(super) struct PassScissors<'a> {
    /// Fallback scissor for batches without one: the full logical
    /// viewport.
    full: ScissorRect,
    /// Sparse-damage filter; `None` = full repaint.
    damage: Option<&'a [ScissorRect]>,
    /// The pass's actual color-attachment rect, at origin.
    target: ScissorRect,
}

/// When the blocks of a dropped boundary entry go back to the boundary
/// buffers' allocators.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockRelease {
    /// At once: nothing can still draw from them.
    Now,
    /// At once, unless the frame being tessellated has used the entry:
    /// then when the next frame begins, by when this one is submitted.
    WhenSubmitted,
}

/// Index-range info for a [`DrawBatch::BoundaryGeometry`] sub-batch.
/// Bundled to keep `dispatch_boundary_geometry`'s arg count under
/// clippy's `too_many_arguments` limit.
struct BoundaryDraw {
    first_index: u32,
    index_count: u32,
    base_vertex: i32,
    uniform_override: Option<u32>,
    is_opaque: bool,
    /// Phase C.1.2.5: when `true`, bind the depth-noop pipeline
    /// variant. Always true for cache replays — boundary vertices
    /// carry `depth = 0.0` placeholders from the legacy depth-unaware
    /// tessellator.
    no_depth: bool,
}

/// Map the per-batch (`is_opaque`, `no_depth`) flags to a
/// [`PipelineVariant`]. `no_depth` (Phase C.1.2.5) overrides
/// `is_opaque`: when a batch is flagged no-depth (boundary slice
/// replay), the depth-noop variant is always bound regardless of the
/// per-segment opacity classification — boundary contents shouldn't
/// write depth or be tested against it.
fn variant_for_batch(is_opaque: bool, no_depth: bool) -> PipelineVariant {
    if no_depth {
        PipelineVariant::DepthNoop
    } else if is_opaque {
        PipelineVariant::Opaque
    } else {
        PipelineVariant::Translucent
    }
}

/// Pipeline variant for promoted-boundary raster composites (audit D5).
///
/// The composite quad samples the boundary's snapshot texture and its
/// uniforms carry a placeholder depth (`StaticGraphicUniforms::depth =
/// 0.0`), not a `batch_sort` depth slot — the same situation as the
/// boundary-slice geometry replays that `variant_for_batch` routes to
/// `DepthNoop` via the `no_depth` flag. Binding the GreaterEqual
/// static-graphic variant instead depth-rejected the quad wherever any
/// opaque primitive wrote a positive depth this frame, making stable
/// boundaries vanish exactly when promotion kicked in. Painter's-order
/// visibility is preserved by dispatch position (the boundary barrier
/// in `batch_sort`), exactly like the geometry replays.
const fn raster_cache_composite_variant() -> PipelineVariant {
    PipelineVariant::DepthNoop
}

/// Pipeline variant for group-blur and backdrop-blur composites
/// (audit E3).
///
/// `vs_composite` hard-codes `position.z = 0.0` — a placeholder, not a
/// `batch_sort` depth slot (`BlurUniforms` has no depth field). Under
/// the GreaterEqual (Translucent) composite pipeline, the quad was
/// depth-rejected wherever any opaque primitive with a nonzero
/// submission index wrote a positive depth this frame: frosted panels
/// vanished exactly over opaque content. DepthNoop (`Always` compare,
/// no write) matches the promoted-boundary composite (audit D5) —
/// painter-order dispatch position carries visibility, which E2's
/// barrier-aware draw-order resolution guarantees (opaque batches
/// never hoist across the blur's Singleton/EffectGroup barrier).
const fn blur_composite_variant() -> PipelineVariant {
    PipelineVariant::DepthNoop
}

/// Above this many damage rects, collapse to the union bounding box:
/// N×K draw calls can exceed a full repaint cost at high K.
const MAX_DAMAGE_SCISSORS: usize = 4;
/// Collapse when the union bbox covers more than this fraction of the
/// viewport; per-rect scissors save less fragment work than they add draws.
const DAMAGE_UNION_RATIO: f32 = 0.6;

/// Do any two of these scissors share a pixel?
///
/// Cheap pairwise test (K is bounded by [`MAX_DAMAGE_SCISSORS`]) that
/// lets the common non-overlapping case skip
/// [`decompose_disjoint_scissors`] and keep its scissors byte-identical
/// to the per-rect mapping.
fn scissors_overlap(scissors: &[ScissorRect]) -> bool {
    scissors
        .iter()
        .enumerate()
        .any(|(i, a)| scissors[i + 1..].iter().any(|b| a.intersect(*b).is_some()))
}

/// Rewrite a set of possibly-overlapping scissors into an equivalent
/// set that covers exactly the same pixels with **no pixel in two
/// rects**.
///
/// This is the correctness guarantee `run_for_scissors` needs:
/// it dispatches every batch once per intersecting damage scissor, so a
/// translucent primitive lying under two overlapping scissors is
/// alpha-composited twice on a partial-repaint frame — each scissor
/// edge becoming a discrete alpha step (client-app's forming-candle
/// swell halo rendering as nested translucent rectangles where the
/// last-price row and crosshair strips cross it). Opaque content hides
/// the bug because a second `Src` write is idempotent.
///
/// Classic band decomposition: cut at every distinct y edge, then
/// inside each horizontal band merge the covered x intervals into
/// maximal spans. Because every band edge is a rect edge, a rect either
/// spans a band completely or misses it. Vertically adjacent bands with
/// identical spans are re-merged so the everyday shapes (disjoint
/// rects, a crosshair) stay at a handful of scissors instead of one per
/// band.
fn decompose_disjoint_scissors(scissors: &[ScissorRect]) -> Vec<ScissorRect> {
    if scissors.len() < 2 {
        return scissors.to_vec();
    }

    let mut edges: Vec<u32> = Vec::with_capacity(scissors.len() * 2);
    for scissor in scissors {
        edges.push(scissor.y);
        edges.push(scissor.bottom());
    }
    edges.sort_unstable();
    edges.dedup();

    let mut out: Vec<ScissorRect> = Vec::new();
    // Index range in `out` holding the previously emitted band, so a
    // band with the same spans can grow those rects instead of adding
    // new ones.
    let mut prev_band = 0..0;
    let mut spans: Vec<(u32, u32)> = Vec::new();

    for pair in edges.windows(2) {
        let (top, bottom) = (pair[0], pair[1]);
        spans.clear();
        for scissor in scissors
            .iter()
            .filter(|s| s.y <= top && s.bottom() >= bottom)
        {
            spans.push((scissor.x, scissor.right()));
        }
        if spans.is_empty() {
            continue;
        }
        spans.sort_unstable();
        // Merge overlapping *and* touching intervals — touching spans
        // are disjoint either way, but merging keeps the scissor count
        // (and therefore the draw-call count) down.
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(spans.len());
        for &(start, end) in &spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }

        let extends_previous = prev_band.len() == merged.len()
            && out[prev_band.clone()]
                .iter()
                .zip(&merged)
                .all(|(rect, &(start, end))| {
                    rect.x == start && rect.right() == end && rect.bottom() == top
                });
        if extends_previous {
            for rect in &mut out[prev_band.clone()] {
                rect.height += bottom - top;
            }
        } else {
            let band_start = out.len();
            out.extend(merged.iter().map(|&(start, end)| ScissorRect {
                x: start,
                y: top,
                width: end - start,
                height: bottom - top,
            }));
            prev_band = band_start..out.len();
        }
    }

    out
}

/// Filter `damage_rects` through `ScissorRect::from_clip`, dropping any
/// rect that misses the viewport and substituting the full-viewport
/// scissor when the rect entirely contains the viewport. Returns `None`
/// if `damage_rects` is `None` (full-viewport repaint).
///
/// When there are more than [`MAX_DAMAGE_SCISSORS`] rects, or their union
/// bounding box covers more than [`DAMAGE_UNION_RATIO`] of the viewport,
/// collapses to a single scissor equal to the clamped union bbox.
///
/// The scissors handed to the pass are always pixel-disjoint: damage
/// rects may overlap (`DamageRegion::coalesce_overlaps` deliberately
/// keeps crossing strips separate), and `run_for_scissors` draws each
/// batch once per intersecting scissor, so overlap would composite
/// translucent content more than once per frame. Overlapping sets go
/// through [`decompose_disjoint_scissors`]; if that decomposition needs
/// more than [`MAX_DAMAGE_SCISSORS`] rects, we collapse to the union
/// bbox instead (one scissor is trivially disjoint).
fn compute_damage_scissors(
    viewport: Size,
    damage_rects: Option<&[Rect]>,
    full_scissor: ScissorRect,
) -> Option<Vec<ScissorRect>> {
    let scissors = damage_rects.map(|rects| {
        // Compute the union bounding box over all damage rects.
        let union = rects.iter().fold(Option::<[f32; 4]>::None, |acc, r| {
            let entry = [r.left(), r.top(), r.right(), r.bottom()];
            Some(match acc {
                None => entry,
                Some([l, t, r2, b]) => [
                    l.min(entry[0]),
                    t.min(entry[1]),
                    r2.max(entry[2]),
                    b.max(entry[3]),
                ],
            })
        });

        // Base the area test on the COVERED area (sum of the individual
        // rect areas), not the union bounding box. Two thin perpendicular
        // strips (e.g. a chart crosshair) have a viewport-spanning union
        // bbox but a small covered area; collapsing them to the bbox would
        // force a full repaint. The summed covered area stays small, so the
        // per-rect path is kept. (The collapse branch below still uses the
        // union bbox to build the single collapsed scissor.)
        let should_collapse = rects.len() > MAX_DAMAGE_SCISSORS || {
            let viewport_area = viewport.width * viewport.height;
            let covered_area: f32 = rects
                .iter()
                .map(|r| (r.right() - r.left()).max(0.0) * (r.bottom() - r.top()).max(0.0))
                .sum();
            viewport_area > 0.0 && covered_area / viewport_area > DAMAGE_UNION_RATIO
        };

        let collapsed = || match union {
            None => vec![],
            Some(bbox) => match ScissorRect::from_clip(bbox, viewport) {
                ClipScissor::Unclipped => vec![full_scissor],
                ClipScissor::Clipped(scissor) => vec![scissor],
                ClipScissor::Culled => vec![],
            },
        };

        if should_collapse {
            collapsed()
        } else {
            let per_rect = rects
                .iter()
                .filter_map(|rect| {
                    match ScissorRect::from_clip(
                        [rect.left(), rect.top(), rect.right(), rect.bottom()],
                        viewport,
                    ) {
                        ClipScissor::Unclipped => Some(full_scissor),
                        ClipScissor::Clipped(scissor) => Some(scissor),
                        ClipScissor::Culled => None,
                    }
                })
                .collect::<Vec<_>>();
            // Overlap is decided in *scissor* space, after the
            // floor/ceil pixel snapping in `from_clip` — two damage
            // rects that only abut in float space can still share a
            // pixel row once snapped.
            if !scissors_overlap(&per_rect) {
                per_rect
            } else {
                let disjoint = decompose_disjoint_scissors(&per_rect);
                if disjoint.len() > MAX_DAMAGE_SCISSORS {
                    collapsed()
                } else {
                    disjoint
                }
            }
        }
    });
    metrics().record_render_damage_scissors(
        scissors
            .as_ref()
            .map_or(1, |scissors| scissors.len() as u64),
    );
    scissors
}

impl UnifiedRenderer {
    /// Render primitives to the given texture view.
    ///
    /// `target_texture` is the underlying texture for `view`. It is required
    /// for backdrop-blur primitives, which sample the framebuffer behind a
    /// surface via `copy_texture_to_texture`. The texture must have
    /// `TextureUsages::COPY_SRC` set; if no backdrop-blur primitives are
    /// present in `primitives`, `target_texture` is unused and may be any
    /// texture (the unified pass does not sample it).
    ///
    /// `encoder` must be submitted before this renderer renders again, and
    /// not dropped: besides the frame's draws it carries the copies that
    /// fill the geometry the frame retained for its repaint boundaries,
    /// which later frames draw from. An encoder the device rejects carries
    /// them nowhere either. The renderer notices that through the error
    /// handler `GraphicsContext` installs on its device, and its next
    /// frame retains the geometry again; on a device with another handler
    /// a rejected encoder is as a dropped one.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        target_texture: &wgpu::Texture,
        primitives: &[Primitive],
        viewport: Size,
        scale_factor: f32,
        damage_rects: Option<&[Rect]>,
        boundary_slices: &[BoundarySlice],
    ) {
        self.render_source(
            encoder,
            view,
            target_texture,
            primitives,
            viewport,
            scale_factor,
            damage_rects,
            boundary_slices,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_source<S: PrimitiveSource + ?Sized>(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        target_texture: &wgpu::Texture,
        source: &S,
        viewport: Size,
        scale_factor: f32,
        damage_rects: Option<&[Rect]>,
        boundary_slices: &[BoundarySlice],
    ) {
        profiling::scope!("unified::render");
        debug_assert!(
            boundary_slices.is_empty() || source.as_slice().is_some(),
            "boundary slices require a contiguous primitive slice"
        );

        // All dispatch routes through `render_source_v2` after Phase
        // C.3.3 removed the legacy gated path. Sources that don't
        // expose a contiguous primitive slice (today: only
        // `DisplayListReplay`) materialize into a per-renderer scratch
        // Vec so v2's slice-based occlusion + `batch_sort` +
        // `draw_order` pipeline can index it. The materialization is a
        // one-time clone of each `Primitive` (most variants share
        // `Arc`-backed payloads, so the per-element cost is bounded);
        // the Vec itself is reused across frames.
        if let Some(primitives) = source.as_slice() {
            self.render_source_v2(
                encoder,
                view,
                target_texture,
                primitives,
                viewport,
                scale_factor,
                damage_rects,
                boundary_slices,
            );
        } else {
            let mut materialized = std::mem::take(&mut self.scratch_materialized_source);
            materialized.clear();
            source.visit_primitives(&mut |primitive| materialized.push(primitive.clone()));
            self.render_source_v2(
                encoder,
                view,
                target_texture,
                &materialized,
                viewport,
                scale_factor,
                damage_rects,
                boundary_slices,
            );
            self.scratch_materialized_source = materialized;
        }
    }

    #[allow(dead_code)]
    fn update_viewport_uniforms(&mut self, viewport: Size) {
        let uniforms = Uniforms {
            viewport_size: [viewport.width, viewport.height],
            origin_offset: [0.0, 0.0],
        };
        let uniform_array = [uniforms];
        let uniform_bytes: &[u8] = bytemuck::cast_slice(&uniform_array);
        if upload_cache::UploadCache::slot_skips(&mut self.upload_cache.uniforms, uniform_bytes) {
            self.upload_cache.skips += 1;
        } else {
            self.queue
                .write_buffer(&self.uniform_buffer, 0, uniform_bytes);
            self.upload_cache.writes += 1;
            self.frame_work.uniform_writes += 1;
        }
    }

    /// Invalidate the per-`RepaintBoundary` geometry cache wholesale when
    /// any cache-version lane (viewport / scale / atlas generation) drifts.
    /// The cached vertices embed pixel positions and atlas UVs tied to the
    /// snapshot-time values; replaying them against changed values would
    /// render at the wrong size, sample the wrong texels, or both.
    ///
    /// The entries' GPU slots are returned to the boundary buffers, and the
    /// raster snapshots made from the entries are dropped with them.
    fn invalidate_stale_boundary_cache(
        &mut self,
        viewport: Size,
        scale_factor: f32,
    ) -> CacheVersion {
        let cache_version = CacheVersion::new(viewport, scale_factor, self.atlas.generation());
        if let Some((_, any)) = self.boundary_geometry_cache.iter().next()
            && any.version != cache_version
        {
            // PF-23: the entries' GPU slots go back to the allocators with
            // them. Left allocated they are lost, because no entry names
            // them any more: every frame of a live resize leaked the slots
            // of every retained boundary, until the buffers had grown to
            // their maximum size and the exhaustion path dropped the whole
            // cache.
            //
            // Nothing can still draw from a slot here. This runs before the
            // frame tessellates anything, so none of its batches names one.
            // The frame before was submitted before this one began: a
            // renderer's frames cannot share a submission, since each
            // rewrites the dynamic vertex buffers from offset zero. And a
            // raster capture job, which copies an entry's segments, does
            // not outlive the frame that queued it (PF-24).
            //
            // ADR-002: the raster cache piggybacks on the boundary
            // geometry cache's version invariant — its snapshots
            // embed scale_factor (via the pixel-space dest_rect) and
            // atlas UVs (text/image content). When CacheVersion
            // drifts, every cached snapshot is stale. Drop them all.
            self.drop_all_boundary_entries();
        }
        cache_version
    }

    fn take_scratch_buffers(&mut self) -> FrameScratch {
        let mut s = FrameScratch {
            vertices: std::mem::take(&mut self.scratch_vertices),
            rounded_rect_vertices: std::mem::take(&mut self.scratch_rounded_rect_vertices),
            line_aa_vertices: std::mem::take(&mut self.scratch_line_aa_vertices),
            path_aa_vertices: std::mem::take(&mut self.scratch_path_aa_vertices),
            indices: std::mem::take(&mut self.scratch_indices),
            batches: std::mem::take(&mut self.scratch_batches),
        };
        s.vertices.clear();
        s.rounded_rect_vertices.clear();
        s.line_aa_vertices.clear();
        s.path_aa_vertices.clear();
        s.indices.clear();
        s.batches.clear();
        s
    }

    fn return_scratch_buffers(&mut self, scratch: FrameScratch) {
        let v_used = scratch.vertices.len();
        let rr_v_used = scratch.rounded_rect_vertices.len();
        let la_v_used = scratch.line_aa_vertices.len();
        let pa_v_used = scratch.path_aa_vertices.len();
        let i_used = scratch.indices.len();
        let b_used = scratch.batches.len();
        self.scratch_vertices = scratch.vertices;
        self.scratch_rounded_rect_vertices = scratch.rounded_rect_vertices;
        self.scratch_line_aa_vertices = scratch.line_aa_vertices;
        self.scratch_path_aa_vertices = scratch.path_aa_vertices;
        self.scratch_indices = scratch.indices;
        self.scratch_batches = scratch.batches;
        self.update_scratch_shrink_window(v_used, rr_v_used, la_v_used, pa_v_used, i_used, b_used);
    }

    /// Drop what a frame queued for a main pass it turns out not to run
    /// (it produced no batch, or its viewport is empty).
    fn discard_pending_offscreen_jobs(&mut self) {
        self.scratch_blur_jobs.clear();
        self.scratch_static_graphic_jobs.clear();
        self.scratch_shader_paint_jobs.clear();
        self.scratch_shader_effect_jobs.clear();
        // PF-11: the frame's uniform overrides go with it, as they do at
        // the end of a main pass. An override is found again by its
        // offset alone, and its bind groups hold this frame's viewport in
        // this frame's arena slot: the next frame's slice with the same
        // drift must build its own.
        self.scratch_boundary_uniform_overrides.clear();
        // PF-24: a raster capture job is rendered at the start of the main
        // pass, so one this frame queued has nowhere to run. It copied an
        // entry's segments as they were in this frame. Left for a later
        // frame's main pass, it passes the capture-id guard there even
        // when that entry is gone and the boundary was populated again
        // from the same capture (under another cache version, or another
        // clip, PF-17), and it snapshots slots that are free or reused.
        // Nothing is lost by dropping it: the boundary stays at the
        // promotion threshold, and its next hit queues a job of its own.
        self.scratch_boundary_raster_capture_jobs.clear();
        // A promoted boundary's composite job goes the same way: it holds
        // the snapshot's texture bind group and a uniform bind group of
        // this frame, and the main pass that would have dropped it does
        // not run. `render` queues none in such a frame today (a composite
        // comes with its batch, from an entry of this frame's cache
        // version, and a frame with a batch and that viewport has a main
        // pass); this keeps it so whatever queues one later.
        self.scratch_boundary_raster_composite_jobs.clear();
        // What the frame populated goes too: the copies that fill those
        // entries' blocks were to be recorded ahead of the main pass.
        self.drop_populations_without_copies();
    }

    /// Drop every entry whose copies are still queued, with its copies:
    /// the populations of a frame whose encoder does not take them. Their
    /// blocks hold nothing and never will, and a later frame would replay
    /// whatever lies there. Nothing drew from them: their slices were
    /// drawn from the frame's own buffers.
    fn drop_populations_without_copies(&mut self) {
        while let Some(copy) = self.scratch_population_copies.pop() {
            self.drop_boundary_entry(copy.boundary_id);
        }
    }

    /// Drop everything retained for boundaries when a GPU error has gone
    /// uncaptured since the frame before this one began.
    ///
    /// A device that finds one command of an encoder invalid runs none of
    /// them: the whole command buffer is left out of its submission. The
    /// error goes to the handler `GraphicsContext` installs on its device,
    /// which counts it, logs it and lets the app carry on. The copies that
    /// fill the blocks of that frame's populations were commands of the
    /// encoder, and so were its raster capture passes. The entries then
    /// name blocks that hold what they held before, the geometry of
    /// whatever boundary had them last, and the snapshots are textures
    /// nothing was drawn into; either would be shown on every frame until
    /// its boundary is captured again.
    ///
    /// The encoder is the caller's, so the renderer cannot ask whether it
    /// ran. The count is what it can read, and the device reports the
    /// error while the encoder is finished and submitted: before the next
    /// frame begins. An error of any other kind on this device moves the
    /// count as well, and so does one on the frame of another renderer
    /// that shares the device: the windows of an app and their
    /// screenshotter do. The entries are dropped then too: their
    /// boundaries are tessellated by this frame and populate again, which
    /// costs a population each and never a wrong pixel. An error on
    /// another device moves another count.
    fn drop_boundary_entries_after_a_gpu_error(&mut self) {
        let errors = self.gpu_errors.get();
        if errors != self.seen_gpu_errors {
            self.seen_gpu_errors = errors;
            self.drop_all_boundary_entries();
        }
    }

    /// Record the copies that fill the blocks of this frame's populations
    /// into the frame's encoder, from the frame's own vertex and index
    /// buffers. From here on the entries can be drawn from.
    ///
    /// This runs once the frame's buffers are final: sized for the frame
    /// (`ensure_buffer_capacities` may have replaced one since the copies
    /// were queued, and a boundary buffer may have grown) and written
    /// (`upload_vertex_buffers`: queue writes land ahead of the encoder's
    /// commands, and a buffer that was replaced is written in full). And
    /// it runs before anything draws from the blocks: the raster capture
    /// passes and the main pass follow in the same encoder.
    ///
    /// A population is complete here, so this is where the gate learns
    /// what one took: the time its blocks and segments took to prepare,
    /// which came with the copies, and the time these commands take to
    /// record. A population whose copies no encoder takes is no sample.
    ///
    /// Every queued copy fills the blocks of an entry that waits for it:
    /// whatever drops such an entry takes its copies out of the queue
    /// ([`Self::drop_boundary_entry`]). A copy without that entry names
    /// blocks the allocators hold again, or have given to another
    /// population, so it is a bug, and it is left out: nothing is written
    /// into those blocks, and the gate learns nothing from it.
    pub(super) fn encode_population_copies(&mut self, encoder: &mut CommandEncoder) {
        let frame_vertices = GeometryPipeline::ALL.map(|pipeline| match pipeline {
            GeometryPipeline::Unified => &self.vertex_buffer,
            GeometryPipeline::RoundedRect => &self.rounded_rect_vertex_buffer,
            GeometryPipeline::LineAA => &self.line_aa_vertex_buffer,
            GeometryPipeline::PathAA => &self.path_aa_vertex_buffer,
        });
        for copy in &self.scratch_population_copies {
            let entry = self
                .boundary_geometry_cache
                .get_mut(&copy.boundary_id)
                .filter(|entry| entry.copies_pending && entry.blocks == copy.blocks);
            debug_assert!(
                entry.is_some(),
                "a queued copy fills the blocks of an entry that waits for it: {:?}",
                copy.boundary_id
            );
            let Some(entry) = entry else { continue };
            entry.copies_pending = false;
            // The recording is timed for a population the gate is handed,
            // and the clock is read for no other.
            let sample = copy
                .sample
                .map(|sample| (sample, self.population_gate.now()));
            self.boundary_buffers.copy_into_blocks(
                encoder,
                copy,
                frame_vertices,
                &self.index_buffer,
            );
            #[cfg(test)]
            self.population_gate
                .worked(super::population_gate::Work::Copies);
            if let Some(((upload, prepared), record_started)) = sample {
                let recorded = self
                    .population_gate
                    .now()
                    .saturating_duration_since(record_started);
                self.population_gate.record(upload, prepared + recorded);
            }
        }
        self.scratch_population_copies.clear();
    }

    fn record_non_empty_render_metrics(&self, primitives_len: usize, scratch: &FrameScratch) {
        let vertex_count = scratch.vertices.len();
        let rounded_rect_vertex_count = scratch.rounded_rect_vertices.len();
        let line_aa_vertex_count = scratch.line_aa_vertices.len();
        let path_aa_vertex_count = scratch.path_aa_vertices.len();
        let index_count = scratch.indices.len();
        let upload_bytes = std::mem::size_of::<Uniforms>()
            + vertex_count * std::mem::size_of::<UnifiedVertex>()
            + rounded_rect_vertex_count * std::mem::size_of::<RoundedRectVertex>()
            + line_aa_vertex_count * std::mem::size_of::<LineAAVertex>()
            + path_aa_vertex_count * std::mem::size_of::<PathAAVertex>()
            + index_count * std::mem::size_of::<u32>();
        metrics().record_render(
            primitives_len as u64,
            (vertex_count + rounded_rect_vertex_count + line_aa_vertex_count + path_aa_vertex_count)
                as u64,
            index_count as u64,
            upload_bytes as u64,
        );
    }

    fn ensure_buffer_capacities(&mut self, scratch: &FrameScratch) {
        self.ensure_vertex_capacity(scratch.vertices.len());
        self.ensure_rounded_rect_vertex_capacity(scratch.rounded_rect_vertices.len());
        self.ensure_line_aa_vertex_capacity(scratch.line_aa_vertices.len());
        self.ensure_path_aa_vertex_capacity(scratch.path_aa_vertices.len());
        self.ensure_index_capacity(scratch.indices.len());
    }

    /// Update the line-AA uniforms each frame so the shader knows the
    /// current viewport (for the NDC transform) and the LUT half-range
    /// (for the d_perp → texel coordinate mapping).
    fn upload_line_aa_uniforms(&mut self, viewport: Size) {
        let line_aa_uniforms =
            LineAAUniforms::new(viewport.width, viewport.height, LINE_AA_INV_LUT_RANGE_HALF);
        let line_aa_uniform_array = [line_aa_uniforms];
        let line_aa_uniform_bytes: &[u8] = bytemuck::cast_slice(&line_aa_uniform_array);
        if upload_cache::UploadCache::slot_skips(
            &mut self.upload_cache.line_aa_uniforms,
            line_aa_uniform_bytes,
        ) {
            self.upload_cache.skips += 1;
        } else {
            self.queue
                .write_buffer(&self.line_aa_uniform_buffer, 0, line_aa_uniform_bytes);
            self.upload_cache.writes += 1;
            self.frame_work.uniform_writes += 1;
        }
    }

    fn apply_upload_delta(
        queue: &wgpu::Queue,
        buffer: &wgpu::Buffer,
        bytes: &[u8],
        slot: &mut Vec<u8>,
        writes: &mut u64,
        skips: &mut u64,
    ) {
        match upload_cache::UploadCache::slot_delta(slot, bytes) {
            upload_cache::UploadDelta::Skip => *skips += 1,
            upload_cache::UploadDelta::Full => {
                queue.write_buffer(buffer, 0, bytes);
                *writes += 1;
            }
            upload_cache::UploadDelta::Range { offset, len } => {
                queue.write_buffer(buffer, offset as u64, &bytes[offset..offset + len]);
                *writes += 1;
            }
        }
    }

    fn upload_vertex_buffers(&mut self, scratch: &FrameScratch) {
        profiling::scope!("unified::write_vertex_buffers");
        if !scratch.vertices.is_empty() {
            Self::apply_upload_delta(
                &self.queue,
                &self.vertex_buffer,
                bytemuck::cast_slice(&scratch.vertices),
                &mut self.upload_cache.vertices,
                &mut self.upload_cache.writes,
                &mut self.upload_cache.skips,
            );
        }
        if !scratch.rounded_rect_vertices.is_empty() {
            Self::apply_upload_delta(
                &self.queue,
                &self.rounded_rect_vertex_buffer,
                bytemuck::cast_slice(&scratch.rounded_rect_vertices),
                &mut self.upload_cache.rounded_rect_vertices,
                &mut self.upload_cache.writes,
                &mut self.upload_cache.skips,
            );
        }
        if !scratch.line_aa_vertices.is_empty() {
            Self::apply_upload_delta(
                &self.queue,
                &self.line_aa_vertex_buffer,
                bytemuck::cast_slice(&scratch.line_aa_vertices),
                &mut self.upload_cache.line_aa_vertices,
                &mut self.upload_cache.writes,
                &mut self.upload_cache.skips,
            );
        }
        if !scratch.path_aa_vertices.is_empty() {
            Self::apply_upload_delta(
                &self.queue,
                &self.path_aa_vertex_buffer,
                bytemuck::cast_slice(&scratch.path_aa_vertices),
                &mut self.upload_cache.path_aa_vertices,
                &mut self.upload_cache.writes,
                &mut self.upload_cache.skips,
            );
        }
        Self::apply_upload_delta(
            &self.queue,
            &self.index_buffer,
            bytemuck::cast_slice(&scratch.indices),
            &mut self.upload_cache.indices,
            &mut self.upload_cache.writes,
            &mut self.upload_cache.skips,
        );
    }

    /// Dispatch offscreen jobs (static graphics / blur / shader-effect) and
    /// walk the main batches list, splitting the main pass at each
    /// `BackdropBlurComposite` boundary. Each segment runs as one render
    /// pass; at each boundary the framebuffer rect is blurred and
    /// composited back, then a new sub-pass with `LoadOp::Load` resumes.
    #[allow(clippy::too_many_arguments)]
    fn run_main_passes_with_backdrop_blur(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        target_texture: &wgpu::Texture,
        viewport: Size,
        batches: &[DrawBatch],
        full_scissor: ScissorRect,
        damage_scissors: Option<&[ScissorRect]>,
    ) {
        // The main pass needs a `Depth32Float` attachment for the
        // opaque-reject path. Cached across frames at the target
        // texture's pixel size — recreating is free if the size hasn't
        // changed.
        let target_size = target_texture.size();
        let depth_view = Some(self.ensure_depth_view(target_size.width, target_size.height));
        // audit C-020 regression: the ACTUAL attachment extent for
        // every scissor set in this pass. `viewport` is the logical
        // tessellation-time size and may disagree with the texture the
        // encoder targets; `run_for_scissors` clamps against this.
        let scissors = PassScissors {
            full: full_scissor,
            damage: damage_scissors,
            target: ScissorRect {
                x: 0,
                y: 0,
                width: target_size.width,
                height: target_size.height,
            },
        };

        // One composite job per `RasterCacheComposite` batch: the job is
        // queued with its batch in `emit_raster_cache_composite`, whose
        // caller culled a clip with no pixels first, and the list is
        // cleared at the end of this function. Its length is this frame's
        // count: O(1), and nothing for a frame with no main pass.
        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.raster_composites += self.scratch_boundary_raster_composite_jobs.len() as u64;
        }

        // ADR-002: capture all pending boundary raster snapshot jobs
        // BEFORE anything else. Each job renders the boundary's
        // retained tessellation into a scratch texture, then inserts
        // into `boundary_raster_cache`. The promotion flag is flipped
        // here so a *future* frame's emission swap will engage; this
        // frame still draws the boundary via `BoundaryGeometry`
        // batches already in the batch list.
        let raster_capture_jobs = std::mem::take(&mut self.scratch_boundary_raster_capture_jobs);
        self.render_boundary_raster_capture_jobs(encoder, &raster_capture_jobs);

        // Take ownership of pending offscreen jobs so the borrow checker is
        // happy when we hand `&self` to the helpers.
        let mut static_graphic_jobs = std::mem::take(&mut self.scratch_static_graphic_jobs);
        let static_graphic_outputs =
            self.render_static_graphic_jobs(encoder, viewport, &static_graphic_jobs);
        let mut blur_jobs = std::mem::take(&mut self.scratch_blur_jobs);
        let blur_outputs = self.render_blur_jobs(encoder, viewport, &blur_jobs);
        let mut shader_effect_jobs = std::mem::take(&mut self.scratch_shader_effect_jobs);
        let shader_effect_outputs =
            self.render_shader_effect_jobs(encoder, viewport, &shader_effect_jobs);

        let backdrop_blur_jobs = std::mem::take(&mut self.scratch_backdrop_blur_jobs);

        let mut segment_start = 0_usize;
        for batch_index in 0..=batches.len() {
            let is_boundary = batch_index == batches.len()
                || matches!(
                    batches.get(batch_index),
                    Some(DrawBatch::BackdropBlurComposite { .. })
                );
            if !is_boundary {
                continue;
            }

            self.render_geometry_segment(
                encoder,
                view,
                depth_view.as_deref(),
                &batches[segment_start..batch_index],
                scissors,
                &static_graphic_outputs,
                &blur_outputs,
                &shader_effect_outputs,
            );

            if let Some(DrawBatch::BackdropBlurComposite {
                job_index,
                dest_rect,
                source_rect,
                radius,
                scissor,
            }) = batches.get(batch_index).copied()
                && let Some(job) = backdrop_blur_jobs.get(job_index)
            {
                Self::run_for_scissors(scissors, scissor, |scissor| {
                    self.run_backdrop_blur_composite(
                        encoder,
                        view,
                        depth_view.as_deref(),
                        target_texture,
                        viewport,
                        job,
                        dest_rect,
                        source_rect,
                        radius,
                        scissor,
                    );
                });
            }

            segment_start = batch_index + 1;
        }

        // Return scratch textures to the pool now that the encoder has
        // captured their last use.
        for output in blur_outputs {
            self.scratch_textures.release(output.final_texture);
        }
        for output in shader_effect_outputs {
            self.scratch_textures.release(output.final_texture);
        }
        blur_jobs.clear();
        self.scratch_blur_jobs = blur_jobs;
        static_graphic_jobs.clear();
        self.scratch_static_graphic_jobs = static_graphic_jobs;
        self.scratch_shader_paint_jobs.clear();
        shader_effect_jobs.clear();
        self.scratch_shader_effect_jobs = shader_effect_jobs;
        // ADR-002: the per-frame raster composite job list is rebuilt
        // by the next frame's tessellation. The capture-job Vec was
        // already consumed by `render_boundary_raster_capture_jobs`.
        self.scratch_boundary_raster_composite_jobs.clear();
        // Wave 1 Phase 6 follow-up: per-frame uniform overrides for
        // animated-boundary pre-promotion replay. Bind groups + their
        // backing buffers are dropped here; the next frame rebuilds
        // exactly what it needs.
        self.scratch_boundary_uniform_overrides.clear();
    }

    /// Complete renderer-owned maintenance after a submitted frame.
    ///
    /// Called by [`Surface::render_primitives_with_damage`](crate::graphics::Surface)
    /// after `queue.submit(...)` so stale retained boundary resources can be
    /// reclaimed without extending their lifetime into a later frame.
    pub fn finalize_frame(&mut self) {
        // Advance GPU pass timing without blocking: start the tagged frame's
        // completion watch, resolve an earlier timed frame the GPU has
        // completed, and collect landed readbacks.
        #[cfg(feature = "gpu-timing")]
        self.gpu_pass_timer.end_frame(&self.device, &self.queue);
        // Drop boundary-cache entries that weren't touched this frame.
        // A boundary that doesn't appear in this frame's slice stream
        // (because its parent was unmounted, hidden, or restructured)
        // shouldn't keep its retained tessellation alive indefinitely.
        // Each dropped entry returns its GPU vertex + index slots so
        // the boundary buffers' allocators can reuse them.
        let current = self.frame_counter;
        self.population_gate.end_frame();
        let stale_ids: Vec<crate::interaction::ElementId> = self
            .boundary_geometry_cache
            .iter()
            .filter(|(_, entry)| entry.last_used_frame != current)
            .map(|(id, _)| *id)
            .collect();
        let _n_dropped = stale_ids.len();
        for id in stale_ids {
            self.drop_boundary_entry(id);
        }

        self.frame_counter = self.frame_counter.wrapping_add(1);
    }

    /// Drop one boundary's retained geometry: its blocks go back to the
    /// boundary buffers' allocators, and its segment list is kept for a
    /// population that follows. What was made from the entry goes with
    /// it: the boundary's raster snapshot, a capture job the frame has
    /// queued for one, and the copies still queued to fill its blocks.
    ///
    /// For a drop outside the tessellation of a frame, when nothing can
    /// still draw from the blocks: an entry no slice of the submitted
    /// frame used, a boundary re-captured in a skipped frame, and a
    /// population whose frame has no main pass. A drop while a frame is
    /// tessellated goes through [`Self::drop_boundary_entry_mid_frame`].
    pub(super) fn drop_boundary_entry(&mut self, id: crate::interaction::ElementId) {
        self.drop_boundary_entry_with(id, BlockRelease::Now);
    }

    /// [`Self::drop_boundary_entry`] while a frame is tessellated: a hit
    /// of another capture or under a wider clip, and the entry a
    /// population replaces.
    ///
    /// An earlier slice of the frame may have replayed the entry, and its
    /// batches draw from the blocks when the frame is submitted, with
    /// whatever they hold then. Returned now, the blocks could be given
    /// to a population later in the frame, whose copies run ahead of
    /// every draw of the frame: the earlier slice would show that
    /// geometry. So the blocks of an entry this frame used are kept until
    /// the next frame begins. Any other entry's go back at once: one
    /// last used by an earlier frame, which is how a boundary that is
    /// captured again is populated into the blocks it had, and one this
    /// frame populated, which nothing has drawn from.
    pub(super) fn drop_boundary_entry_mid_frame(&mut self, id: crate::interaction::ElementId) {
        self.drop_boundary_entry_with(id, BlockRelease::WhenSubmitted);
    }

    fn drop_boundary_entry_with(
        &mut self,
        id: crate::interaction::ElementId,
        release: BlockRelease,
    ) {
        if let Some(entry) = self.boundary_geometry_cache.remove(&id) {
            if entry.copies_pending {
                self.scratch_population_copies
                    .retain(|copy| copy.boundary_id != id);
                self.boundary_buffers.free_blocks(&entry.blocks);
            } else if release == BlockRelease::WhenSubmitted
                && entry.last_used_frame == self.frame_counter
            {
                self.retired_boundary_blocks.push(entry.blocks);
            } else {
                self.boundary_buffers.free_blocks(&entry.blocks);
            }
            self.boundary_segment_lists.give(entry.segments);
        }
        // ADR-002: a boundary that drops out of the geometry cache
        // also drops out of the raster cache — its snapshot would
        // never be composited again (no live BoundaryGeometryCache
        // entry to flip `raster_promoted` against), and the
        // snapshot's bytes are pure leak.
        self.boundary_raster_cache.remove(id);
        // A capture job copied the entry's segments, which draw from the
        // blocks just returned. The capture pass knows a job's entry by
        // its capture id, and the entry that takes this one's place in
        // the same frame can be of the same capture: a second slice of
        // it under a clip this entry did not cover (PF-17). Left queued,
        // the job would draw the old segments from the new entry's blocks
        // and mark that entry promoted.
        self.scratch_boundary_raster_capture_jobs
            .retain(|job| job.boundary_id != id);
    }

    /// Drop every boundary's retained geometry at once, and the raster
    /// snapshots made from it. Every slot of the boundary buffers goes
    /// back to its allocator, also one no entry names; the buffers and
    /// their contents are untouched. The entries' segment lists are kept
    /// for the populations that follow, as far as the pool holds them.
    /// No copy stays queued into a block, and no block stays kept for a
    /// later return: the allocators hold them all again.
    pub(super) fn drop_all_boundary_entries(&mut self) {
        for (_, entry) in self.boundary_geometry_cache.drain() {
            self.boundary_segment_lists.give(entry.segments);
        }
        self.scratch_population_copies.clear();
        self.retired_boundary_blocks.clear();
        self.boundary_buffers.clear_all();
        self.boundary_raster_cache.clear();
    }

    /// Account for a frame the compositor consumed but did not render: its
    /// acquire failed, or its damage was empty (V1-D14).
    ///
    /// Rendering the frame that re-captured a boundary retires the
    /// boundary's retained geometry: a `cache_hit = false` slice leaves the
    /// entry untouched, and [`Self::finalize_frame`] drops untouched
    /// entries. A skipped frame reaches neither, so the entry of every
    /// boundary it re-captured is dropped here, and its GPU slots are free
    /// before the next frame populates.
    ///
    /// This is housekeeping, not what keeps a stale entry off the screen.
    /// A boundary this frame replayed keeps its entry. So does a boundary
    /// the frame does not list, and that one may well have changed: it
    /// re-captures without recording a slice whenever it is rendered inside
    /// a blur, a compositing group or another boundary. Whatever a skipped
    /// frame hides, an entry is replayed only for a slice that names the
    /// capture it was populated from
    /// ([`BoundarySlice::capture_id`], PF-1), and an entry no later frame
    /// touches is dropped by that frame's [`Self::finalize_frame`].
    ///
    /// The skipped frame's population budget ends here too, as
    /// `finalize_frame` ends a rendered frame's.
    pub(crate) fn note_skipped_frame(&mut self, boundary_slices: &[BoundarySlice]) {
        // A render stage start handed over for this frame goes with it
        // (PF-15): it must not bound the next frame that is rendered.
        self.population_gate.end_frame();
        for slice in boundary_slices {
            if !slice.cache_hit {
                self.drop_boundary_entry(slice.boundary_id);
            }
        }
    }

    /// Tag the timed passes of the next submitted frame with `frame_id`
    /// (`gpu-timing`). `Compositor::composite` calls this for each frame it
    /// is about to render. A frame it skips before that (empty damage, or a
    /// held acquire that failed) is never tagged, and one whose lazy acquire
    /// fails has its tag dropped by `cancel_gpu_timing_frame`.
    /// An offscreen caller, such as a T2 runner, calls it before `render`,
    /// then submits and calls `finalize_frame`, on a device created with
    /// `TIMESTAMP_QUERY`.
    ///
    /// Frames are sampled. At most one timed frame is in flight, so while an
    /// earlier timed frame has not yet been resolved, this frame runs
    /// untimed:
    /// - 1 frame in 2 is timed when frames are paced (the GPU finishes each
    ///   frame before the next one);
    /// - roughly 1 in 3 when they are not, with two or three frames in
    ///   flight as a swapchain allows;
    /// - far fewer in unbounded bursts that outrun the GPU.
    ///
    /// Compute GPU percentiles over the frames that report. For per-frame
    /// GPU budgets, pace the frames: a pass that starts while the GPU is
    /// still busy with earlier frames overlaps that work and reads longer.
    /// Queries are resolved only after the GPU has completed the frame,
    /// because on Apple Metal a resolve in the frame's own command buffer
    /// races the pass's end timestamp and reads `end < begin`.
    #[cfg(feature = "gpu-timing")]
    pub fn begin_gpu_timing_frame(&mut self, frame_id: u64) {
        self.gpu_pass_timer.begin_frame(frame_id);
    }

    /// Drop the GPU-timing tag of a frame that recorded no timed pass, such
    /// as one the surface skipped at acquire (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    pub(crate) fn cancel_gpu_timing_frame(&mut self) {
        self.gpu_pass_timer.cancel_frame();
    }

    /// Move finished main-pass GPU timings into `out` (`gpu-timing`). A
    /// timed frame's result arrives about two frames after its submit, as
    /// later frames run `finalize_frame`, or after
    /// [`Self::flush_gpu_timing`].
    #[cfg(feature = "gpu-timing")]
    pub fn drain_gpu_frame_timings(&mut self, out: &mut Vec<kui_frame::timings::GpuFrameTiming>) {
        self.gpu_pass_timer.drain_finished(out);
    }

    /// Finish GPU timing for every frame submitted so far (`gpu-timing`).
    /// It waits for the timed frame in flight, resolves its queries and
    /// waits for their readback, so that its result is drainable with
    /// [`Self::drain_gpu_frame_timings`].
    ///
    /// This is for headless callers, such as the kui-canary T2 runner,
    /// after their last frame's `finalize_frame`. It blocks on the GPU
    /// (`device.poll` with a wait of at most 10 s each time), so a windowed
    /// render thread never calls it. There, later frames resolve and collect
    /// without blocking. `device` must be the device this renderer was
    /// created with.
    #[cfg(feature = "gpu-timing")]
    pub fn flush_gpu_timing(&mut self, device: &wgpu::Device) {
        debug_assert!(
            *device == *self.device,
            "flush_gpu_timing needs the renderer's own device"
        );
        self.gpu_pass_timer.flush(device, &self.queue);
    }

    /// Whether main-pass GPU timing is active on this renderer's device.
    #[cfg(feature = "gpu-timing")]
    pub const fn gpu_timing_status(&self) -> crate::metrics::GpuTimingStatus {
        self.gpu_pass_timer.status()
    }

    /// Render one contiguous segment of draw batches as a single render
    /// pass with `LoadOp::Load` (so we can stack on top of any prior
    /// segment plus any backdrop-blur composite).
    ///
    /// `depth_view` is always `Some` after Phase C.3.3 — the dispatch
    /// path uses depth for opaque-reject and every shape pipeline
    /// declares a matching depth-stencil state. The `Option` is
    /// retained so the offscreen scratch passes (which need no depth)
    /// can pass `None`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_geometry_segment(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        depth_view: Option<&TextureView>,
        batches: &[DrawBatch],
        scissors: PassScissors<'_>,
        static_graphic_outputs: &[StaticGraphicOutput],
        blur_outputs: &[BlurOutput],
        shader_effect_outputs: &[ShaderEffectOutput],
    ) {
        if batches.is_empty() {
            return;
        }
        profiling::scope!("unified::render_geometry_segment");

        let depth_stencil_attachment =
            depth_view.map(|view| wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: Some(wgpu::Operations {
                    // Clear to far plane: `GreaterEqual` compare passes
                    // for every primitive's depth in `[0, 1)`.
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            });

        let pass_descriptor = wgpu::RenderPassDescriptor {
            label: Some("kui_unified_render_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        };

        #[cfg(not(feature = "gpu-timing"))]
        {
            let mut render_pass = encoder.begin_render_pass(&pass_descriptor);
            let composites = self.fill_main_pass(
                &mut render_pass,
                batches,
                scissors,
                static_graphic_outputs,
                blur_outputs,
                shader_effect_outputs,
            );
            drop(render_pass);
            self.frame_work.effect_composites += composites;
        }
        // `scoped_render_pass` takes `&self`, so the closure can re-borrow
        // `self` for `fill_main_pass`. The closure returns nothing, so it
        // writes the pass's composite count to a local that is added to the
        // frame's work once both borrows end.
        #[cfg(feature = "gpu-timing")]
        {
            let mut composites = 0_u64;
            self.gpu_pass_timer
                .scoped_render_pass(encoder, pass_descriptor, |render_pass| {
                    composites = self.fill_main_pass(
                        render_pass,
                        batches,
                        scissors,
                        static_graphic_outputs,
                        blur_outputs,
                        shader_effect_outputs,
                    );
                });
            self.frame_work.effect_composites += composites;
        }
    }

    /// Drive one main pass — bind pipelines, set scissors, issue draw calls.
    ///
    /// Extracted from [`render_geometry_segment`] so the gpu-timing-on and
    /// gpu-timing-off paths share one body. Takes `&self` because every
    /// resource referenced here (pipelines, bind groups, vertex buffers,
    /// shader-paint scratch jobs) is read-only at draw time.
    ///
    /// Returns the pass's effect composite draws, which the caller adds to
    /// the frame's work.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) fn fill_main_pass(
        &self,
        render_pass: &mut wgpu::RenderPass<'_>,
        batches: &[DrawBatch],
        scissors: PassScissors<'_>,
        static_graphic_outputs: &[StaticGraphicOutput],
        blur_outputs: &[BlurOutput],
        shader_effect_outputs: &[ShaderEffectOutput],
    ) -> u64 {
        // No entry-point index-buffer bind (audit E9): the first
        // geometry/boundary dispatch binds its source's index buffer
        // via the `needs_index_rebind` transition check; composite
        // dispatches never read it.
        let mut state = PassDrawState {
            pipeline: None,
            source: None,
            boundary_uniform_override: BoundaryOverrideState::Unknown,
            draw_calls: 0,
            effect_composites: 0,
            uniforms: SlotZeroUniforms::default(),
        };
        // Track pipeline rebinds across the batch loop so the per-pass
        // summary can report how many GPU `set_pipeline` calls the
        // dispatch state machine actually issued (vs. how many it
        // elided via the `state.pipeline` cache).
        let mut last_pipeline: Option<BoundPipeline> = None;

        for batch in batches {
            match *batch {
                DrawBatch::Geometry {
                    pipeline,
                    scissor,
                    is_opaque,
                    no_depth,
                    uniform_override,
                    start_index,
                    end_index,
                } => self.dispatch_geometry(
                    render_pass,
                    scissors,
                    &mut state,
                    pipeline,
                    scissor,
                    is_opaque,
                    no_depth,
                    uniform_override,
                    start_index..end_index,
                ),
                DrawBatch::BoundaryGeometry {
                    pipeline,
                    scissor,
                    is_opaque,
                    first_index,
                    index_count,
                    base_vertex,
                    uniform_override,
                } => self.dispatch_boundary_geometry(
                    render_pass,
                    scissors,
                    &mut state,
                    pipeline,
                    scissor,
                    BoundaryDraw {
                        first_index,
                        index_count,
                        base_vertex,
                        uniform_override,
                        is_opaque,
                        // Phase C.1.2.5: cache replay vertices carry
                        // `depth = 0.0` placeholders — always route
                        // through the depth-noop pipeline variant so
                        // they paint regardless of pre-slice depth-
                        // buffer contents.
                        no_depth: true,
                    },
                ),
                DrawBatch::BlurComposite {
                    job_index, scissor, ..
                } => {
                    let Some(composite) = blur_outputs.get(job_index) else {
                        continue;
                    };
                    self.dispatch_blur_composite(
                        render_pass,
                        scissors,
                        &mut state,
                        scissor,
                        composite,
                    );
                }
                DrawBatch::StaticGraphicComposite {
                    job_index, scissor, ..
                } => {
                    let Some(composite) = static_graphic_outputs.get(job_index) else {
                        continue;
                    };
                    self.dispatch_static_graphic_composite(
                        render_pass,
                        scissors,
                        &mut state,
                        scissor,
                        composite,
                    );
                }
                // Boundaries are stripped by the segment splitter; if
                // one slipped through, skip rather than panic.
                DrawBatch::BackdropBlurComposite { .. } => {}
                DrawBatch::ShaderPaint {
                    job_index, scissor, ..
                } => {
                    self.dispatch_shader_paint(
                        render_pass,
                        scissors,
                        &mut state,
                        scissor,
                        job_index,
                    );
                }
                DrawBatch::ShaderEffectComposite {
                    job_index, scissor, ..
                } => {
                    let Some(output) = shader_effect_outputs.get(job_index) else {
                        continue;
                    };
                    self.dispatch_shader_effect_composite(
                        render_pass,
                        scissors,
                        &mut state,
                        scissor,
                        output,
                    );
                }
                DrawBatch::RasterCacheComposite {
                    job_index, scissor, ..
                } => {
                    let Some(job) = self.scratch_boundary_raster_composite_jobs.get(job_index)
                    else {
                        continue;
                    };
                    self.dispatch_raster_cache_composite(
                        render_pass,
                        scissors,
                        &mut state,
                        scissor,
                        job,
                    );
                }
            }
            // The dispatch helpers update `state.pipeline` only when they
            // issue a `set_pipeline`. A change between iterations is a real
            // GPU pipeline switch; shader/composite arms reset it to `None`,
            // which also counts as a switch away from the bound geometry
            // pipeline.
            if state.pipeline != last_pipeline {
                last_pipeline = state.pipeline;
            }
        }
        // Flush the locally-accumulated draw-call counter to the global
        // atomic once at end-of-pass. Per-call atomic adds were measured
        // at ~400 µs on a 3K-draw frame (chart_grid_stress, macOS Metal,
        // metrics feature enabled); a single end-of-pass flush keeps the
        // hot path out of the contended counter.
        metrics().inc_render_draw_calls(state.draw_calls);
        state.effect_composites
    }

    /// The slot-0 uniform bind groups of a geometry draw, as
    /// `(unified / rounded-rect / path-AA, line-AA)`.
    ///
    /// The default (`uniform_override = None`) is the frame-global pair
    /// built by `update_viewport_uniforms` with `origin_offset = 0`. A
    /// `Some(idx)` override carries a translate-only `origin_offset`
    /// for an animated boundary whose vertex bytes sit at the
    /// captured-frame position (Wave 1 Phase 6 follow-up): the shader
    /// adds it to every vertex position before the NDC transform, so
    /// those vertices land at the current world position. The bytes
    /// are either retained geometry being replayed, or the same
    /// geometry tessellated this frame for an uncached draw.
    ///
    /// Both pairs bind their uniform at the start of their own binding
    /// (a one-struct buffer, or the override's arena slice), so the
    /// geometry binds pass dynamic offset 0.
    fn geometry_uniform_bind_groups(
        &self,
        uniform_override: Option<u32>,
    ) -> (&wgpu::BindGroup, &wgpu::BindGroup) {
        match uniform_override {
            Some(idx) => {
                let entry = &self.scratch_boundary_uniform_overrides[idx as usize];
                (&entry.unified_bg, &entry.line_aa_bg)
            }
            None => (&self.uniform_bind_group, &self.line_aa_uniform_bind_group),
        }
    }

    /// Bind the geometry pipeline + groups + vertex buffer for the
    /// dynamic per-frame vertex/index source.
    ///
    /// `variant` selects between the three pipeline variants built in
    /// B.5.3 / C.1.2.5:
    /// - [`PipelineVariant::Opaque`] (`Src` blend, depth-write
    ///   enabled) — participates in early-Z rejection against the
    ///   depth buffer.
    /// - [`PipelineVariant::Translucent`] (`SrcOver` blend, no
    ///   depth-write) — preserves the painter's-order alpha-composite
    ///   contract while still reading depth.
    /// - [`PipelineVariant::DepthNoop`] (alpha blend, no
    ///   depth-write, `Always` depth compare) — paints regardless of
    ///   depth. Used by the snapshot path's just-tessellated boundary
    ///   slice batches whose vertices carry `depth = 0.0`
    ///   placeholders.
    ///
    /// `uniform_override` selects the slot-0 uniform bind group — see
    /// [`Self::geometry_uniform_bind_groups`].
    fn bind_geometry_pipeline_dynamic<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        uniforms: &mut SlotZeroUniforms<'a>,
        pipeline: GeometryPipeline,
        variant: PipelineVariant,
        uniform_override: Option<u32>,
    ) {
        let (unified_bg, line_aa_bg) = self.geometry_uniform_bind_groups(uniform_override);
        // Pick the pipeline variant: opaque / translucent / depth-noop
        // per `variant`.
        match pipeline {
            GeometryPipeline::Unified => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.pipeline_opaque,
                    PipelineVariant::Translucent => &self.pipeline,
                    PipelineVariant::DepthNoop => &self.pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, unified_bg, 0);
                render_pass.set_bind_group(1, self.atlas.bind_group(), &[]);
                render_pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            }
            GeometryPipeline::RoundedRect => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.rounded_rect_pipeline_opaque,
                    PipelineVariant::Translucent => &self.rounded_rect_pipeline,
                    PipelineVariant::DepthNoop => &self.rounded_rect_pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, unified_bg, 0);
                render_pass.set_vertex_buffer(0, self.rounded_rect_vertex_buffer.slice(..));
            }
            GeometryPipeline::LineAA => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.line_aa_pipeline_opaque,
                    PipelineVariant::Translucent => &self.line_aa_pipeline,
                    PipelineVariant::DepthNoop => &self.line_aa_pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, line_aa_bg, 0);
                render_pass.set_bind_group(1, &self.line_aa_lut_bind_group, &[]);
                render_pass.set_vertex_buffer(0, self.line_aa_vertex_buffer.slice(..));
            }
            GeometryPipeline::PathAA => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.path_aa_pipeline_opaque,
                    PipelineVariant::Translucent => &self.path_aa_pipeline,
                    PipelineVariant::DepthNoop => &self.path_aa_pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, unified_bg, 0);
                render_pass.set_vertex_buffer(0, self.path_aa_vertex_buffer.slice(..));
            }
        }
        // Index buffer intentionally NOT bound here (audit E9): it
        // depends only on the buffer source, so the dispatch sites
        // bind it exactly on source transitions.
    }

    /// Bind the geometry pipeline + groups + vertex buffer for the
    /// retained boundary-slice source (Phase 4 stable-slot allocator).
    ///
    /// `variant` selects the B.5.3 / C.1.2.5 pipeline variant — see
    /// [`Self::bind_geometry_pipeline_dynamic`] for details. Under v2,
    /// cache-replay paths always pass `DepthNoop` because the cached
    /// vertices carry `depth = 0.0` placeholders from the legacy
    /// depth-unaware tessellator and would fail `GreaterEqual` against
    /// any positive pre-slice depth.
    fn bind_geometry_pipeline_boundary<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        uniforms: &mut SlotZeroUniforms<'a>,
        pipeline: GeometryPipeline,
        variant: PipelineVariant,
        uniform_override: Option<u32>,
    ) {
        let (unified_bg, line_aa_bg) = self.geometry_uniform_bind_groups(uniform_override);
        // Pick the pipeline variant: opaque / translucent / depth-noop
        // per `variant`.
        match pipeline {
            GeometryPipeline::Unified => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.pipeline_opaque,
                    PipelineVariant::Translucent => &self.pipeline,
                    PipelineVariant::DepthNoop => &self.pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, unified_bg, 0);
                render_pass.set_bind_group(1, self.atlas.bind_group(), &[]);
                render_pass.set_vertex_buffer(0, self.boundary_buffers.unified.buffer.slice(..));
            }
            GeometryPipeline::RoundedRect => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.rounded_rect_pipeline_opaque,
                    PipelineVariant::Translucent => &self.rounded_rect_pipeline,
                    PipelineVariant::DepthNoop => &self.rounded_rect_pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, unified_bg, 0);
                render_pass
                    .set_vertex_buffer(0, self.boundary_buffers.rounded_rect.buffer.slice(..));
            }
            GeometryPipeline::LineAA => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.line_aa_pipeline_opaque,
                    PipelineVariant::Translucent => &self.line_aa_pipeline,
                    PipelineVariant::DepthNoop => &self.line_aa_pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, line_aa_bg, 0);
                render_pass.set_bind_group(1, &self.line_aa_lut_bind_group, &[]);
                render_pass.set_vertex_buffer(0, self.boundary_buffers.line_aa.buffer.slice(..));
            }
            GeometryPipeline::PathAA => {
                let pipeline = match variant {
                    PipelineVariant::Opaque => &self.path_aa_pipeline_opaque,
                    PipelineVariant::Translucent => &self.path_aa_pipeline,
                    PipelineVariant::DepthNoop => &self.path_aa_pipeline_no_depth,
                };
                render_pass.set_pipeline(pipeline);
                uniforms.bind(render_pass, unified_bg, 0);
                render_pass.set_vertex_buffer(0, self.boundary_buffers.path_aa.buffer.slice(..));
            }
        }
        // Index buffer intentionally NOT bound here (audit E9): it
        // depends only on the buffer source, so the dispatch sites
        // bind it exactly on source transitions.
    }

    /// Dispatch a dynamic-source [`DrawBatch::Geometry`] sub-batch:
    /// rebind pipeline+buffers if state diverges, then issue
    /// `draw_indexed` once per scissor in the damage filter.
    ///
    /// `no_depth` (Phase C.1.2.5) routes the batch through the
    /// depth-noop pipeline variant; set by the snapshot path of
    /// `try_handle_boundary_slice` for its just-tessellated boundary
    /// content. Surrounding non-boundary batches pass `no_depth =
    /// false` so they get the normal opaque / translucent treatment.
    ///
    /// `uniform_override` is `Some` only for a boundary slice drawn
    /// uncached from captured-frame bytes (see
    /// [`DrawBatch::Geometry`]); it binds that slice's `origin_offset`
    /// uniform in place of the frame-global one.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_geometry<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        scissors: PassScissors<'_>,
        state: &mut PassDrawState<'a>,
        pipeline: GeometryPipeline,
        scissor: Option<ScissorRect>,
        is_opaque: bool,
        no_depth: bool,
        uniform_override: Option<u32>,
        index_range: std::ops::Range<u32>,
    ) {
        let variant = variant_for_batch(is_opaque, no_depth);
        let desired = BoundPipeline::geometry(pipeline, variant);
        // As in `dispatch_boundary_geometry`: a change of uniform
        // override alone forces a rebind, because the rebind is what
        // sets the slot-0 bind group.
        let needs_rebind = state.pipeline != Some(desired)
            || state.source != Some(BufferSource::Dynamic)
            || !state.boundary_uniform_override.matches(uniform_override);
        if needs_rebind {
            // Index buffer is keyed by source alone (audit E9) — skip
            // it on pipeline/override-only transitions.
            if state.needs_index_rebind(BufferSource::Dynamic) {
                render_pass
                    .set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            }
            self.bind_geometry_pipeline_dynamic(
                render_pass,
                &mut state.uniforms,
                pipeline,
                variant,
                uniform_override,
            );
            state.pipeline = Some(desired);
            state.source = Some(BufferSource::Dynamic);
            state.boundary_uniform_override =
                BoundaryOverrideState::from_requested(uniform_override);
        }
        let mut draws: u64 = 0;
        Self::run_for_scissors(scissors, scissor, |scissor| {
            render_pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            render_pass.draw_indexed(index_range.clone(), 0, 0..1);
            draws += 1;
        });
        state.draw_calls += draws;
    }

    /// Dispatch a boundary-source [`DrawBatch::BoundaryGeometry`]
    /// sub-batch: rebind pipeline+buffers if state diverges, then issue
    /// `draw_indexed` against the retained boundary buffer with
    /// `base_vertex` offset.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_boundary_geometry<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        scissors: PassScissors<'_>,
        state: &mut PassDrawState<'a>,
        pipeline: GeometryPipeline,
        scissor: Option<ScissorRect>,
        draw: BoundaryDraw,
    ) {
        let variant = variant_for_batch(draw.is_opaque, draw.no_depth);
        let desired = BoundPipeline::geometry(pipeline, variant);
        // A pipeline rebind always implies fresh uniform bind groups
        // (the rebind path binds slot 0's uniforms). So a
        // change in `uniform_override` only forces a rebind on its own
        // when the pipeline+source state is otherwise stable — see
        // `bind_geometry_pipeline_boundary` for the slot assignments.
        let needs_rebind = state.pipeline != Some(desired)
            || state.source != Some(BufferSource::Boundary)
            || !state
                .boundary_uniform_override
                .matches(draw.uniform_override);
        if needs_rebind {
            // Index buffer is keyed by source alone (audit E9) — skip
            // it on pipeline/override-only transitions.
            if state.needs_index_rebind(BufferSource::Boundary) {
                render_pass.set_index_buffer(
                    self.boundary_buffers.index_buffer.slice(..),
                    wgpu::IndexFormat::Uint32,
                );
            }
            self.bind_geometry_pipeline_boundary(
                render_pass,
                &mut state.uniforms,
                pipeline,
                variant,
                draw.uniform_override,
            );
            state.pipeline = Some(desired);
            state.source = Some(BufferSource::Boundary);
            state.boundary_uniform_override =
                BoundaryOverrideState::from_requested(draw.uniform_override);
        }
        let mut draws: u64 = 0;
        Self::run_for_scissors(scissors, scissor, |scissor| {
            render_pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            render_pass.draw_indexed(
                draw.first_index..draw.first_index + draw.index_count,
                draw.base_vertex,
                0..1,
            );
            draws += 1;
        });
        state.draw_calls += draws;
    }

    /// Dispatch a group-blur composite quad. Binds the variant selected
    /// by [`blur_composite_variant`] (DepthNoop, audit E3): the quad's
    /// `position.z` is a hard-coded 0.0 placeholder, so the
    /// GreaterEqual variant would reject it against any opaque content
    /// drawn this frame.
    fn dispatch_blur_composite<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        scissors: PassScissors<'_>,
        state: &mut PassDrawState<'a>,
        scissor: Option<ScissorRect>,
        composite: &BlurOutput,
    ) {
        let (uniforms, offset) = self.uniform_ring.bind(composite.uniform_slot);
        render_pass.set_pipeline(self.blur_composite_pipeline_for_variant());
        state.uniforms.bind(render_pass, uniforms, offset);
        render_pass.set_bind_group(1, composite.texture_bind_group.as_ref(), &[]);
        state.pipeline = Some(BoundPipeline {
            kind: PipelineKind::BlurComposite,
            variant: blur_composite_variant(),
        });
        let mut draws: u64 = 0;
        Self::run_for_scissors(scissors, scissor, |scissor| {
            render_pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            render_pass.draw(0..6, 0..1);
            draws += 1;
        });
        state.draw_calls += draws;
        state.effect_composites += draws;
    }

    /// Dispatch a raster-cache composite — one textured quad sampling
    /// the boundary's snapshot texture, sized by `dest_rect` and
    /// clipped by `scissor`. Reuses the static-graphic composite
    /// shader + layout — both compose an RGBA8 texture at a destination
    /// rect, so the wiring matches. See ADR-002.
    ///
    /// Binds the variant selected by
    /// [`raster_cache_composite_variant`] (DepthNoop, audit D5): the
    /// quad's uniform depth is a placeholder, so the GreaterEqual
    /// variants would reject it against any opaque content drawn this
    /// frame.
    ///
    /// The composite uniform bind group lives on `job`
    /// (built upfront in `emit_raster_cache_composite`); this path
    /// just binds and draws. The group binds its own arena slice, so
    /// it binds at dynamic offset 0.
    fn dispatch_raster_cache_composite<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        scissors: PassScissors<'_>,
        state: &mut PassDrawState<'a>,
        scissor: Option<ScissorRect>,
        job: &'a super::boundary_raster_cache::RasterComposeJob,
    ) {
        let pipeline = match raster_cache_composite_variant() {
            PipelineVariant::DepthNoop => &self.static_graphic_pipeline_no_depth,
            PipelineVariant::Translucent => &self.static_graphic_pipeline,
            PipelineVariant::Opaque => &self.static_graphic_pipeline_opaque,
        };
        render_pass.set_pipeline(pipeline);
        state.uniforms.bind(render_pass, &job.uniform_bind_group, 0);
        render_pass.set_bind_group(1, job.texture_bind_group.as_ref(), &[]);
        state.pipeline = Some(BoundPipeline {
            kind: PipelineKind::StaticGraphic,
            variant: raster_cache_composite_variant(),
        });
        let mut draws: u64 = 0;
        Self::run_for_scissors(scissors, scissor, |scissor| {
            render_pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            render_pass.draw(0..6, 0..1);
            draws += 1;
        });
        state.draw_calls += draws;
    }

    fn dispatch_static_graphic_composite<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        scissors: PassScissors<'_>,
        state: &mut PassDrawState<'a>,
        scissor: Option<ScissorRect>,
        composite: &StaticGraphicOutput,
    ) {
        let (uniforms, offset) = self.uniform_ring.bind(composite.uniform_slot);
        render_pass.set_pipeline(&self.static_graphic_pipeline);
        state.uniforms.bind(render_pass, uniforms, offset);
        render_pass.set_bind_group(1, composite.texture_bind_group.as_ref(), &[]);
        state.pipeline = Some(BoundPipeline {
            kind: PipelineKind::StaticGraphic,
            variant: PipelineVariant::Translucent,
        });
        let mut draws: u64 = 0;
        Self::run_for_scissors(scissors, scissor, |scissor| {
            render_pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            render_pass.draw(0..6, 0..1);
            draws += 1;
        });
        state.draw_calls += draws;
    }

    fn dispatch_shader_paint<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        scissors: PassScissors<'_>,
        state: &mut PassDrawState<'a>,
        scissor: Option<ScissorRect>,
        job_index: usize,
    ) {
        let Some(job) = self.scratch_shader_paint_jobs.get(job_index) else {
            return;
        };
        let shader_idx = job.shader_id.raw() as usize;
        let Some(Some(pipeline)) = self.shader_pipelines.get(shader_idx) else {
            return;
        };
        let (engine, engine_offset) = self.uniform_ring.bind(job.engine_slot);
        let (user, user_offset) = self.uniform_ring.bind(job.user_slot);
        render_pass.set_pipeline(pipeline);
        state.uniforms.bind(render_pass, engine, engine_offset);
        bind_uniforms(render_pass, 1, user, user_offset);
        // Reset the cached pipeline tag so a following geometry batch rebinds.
        state.pipeline = None;
        let mut draws: u64 = 0;
        Self::run_for_scissors(scissors, scissor, |scissor| {
            render_pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            render_pass.draw(0..6, 0..1);
            draws += 1;
        });
        state.draw_calls += draws;
    }

    fn dispatch_shader_effect_composite<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'_>,
        scissors: PassScissors<'_>,
        state: &mut PassDrawState<'a>,
        scissor: Option<ScissorRect>,
        output: &ShaderEffectOutput,
    ) {
        let shader_idx = output.shader_id.raw() as usize;
        let Some(Some(pipeline)) = self.shader_pipelines.get(shader_idx) else {
            return;
        };
        let (engine, engine_offset) = self.uniform_ring.bind(output.engine_slot);
        let (user, user_offset) = self.uniform_ring.bind(output.user_slot);
        render_pass.set_pipeline(pipeline);
        state.uniforms.bind(render_pass, engine, engine_offset);
        bind_uniforms(render_pass, 1, user, user_offset);
        render_pass.set_bind_group(2, output.texture_bind_group.as_ref(), &[]);
        state.pipeline = None;
        let mut draws: u64 = 0;
        Self::run_for_scissors(scissors, scissor, |scissor| {
            render_pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            render_pass.draw(0..6, 0..1);
            draws += 1;
        });
        state.draw_calls += draws;
        state.effect_composites += draws;
    }

    /// Resolve one batch's scissor against the pass context and invoke
    /// `f` once per final scissor (once per intersecting damage rect,
    /// or once outright on full repaints).
    ///
    /// audit C-020 regression: every scissor is clamped to the pass's
    /// ACTUAL attachment extent here, at the single choke point in
    /// front of `set_scissor_rect`. Batch scissors are built against
    /// the logical viewport — which can legitimately disagree with the
    /// attachment (wrapper clips past the fold, retained scissors
    /// replayed across a resize) — and one escaped scissor makes wgpu
    /// reject the frame's WHOLE command buffer at submit: a black
    /// frame. An empty intersection means the batch is entirely
    /// off-target; its draws are skipped.
    pub(super) fn run_for_scissors(
        scissors: PassScissors<'_>,
        batch_scissor: Option<ScissorRect>,
        mut f: impl FnMut(ScissorRect),
    ) {
        let Some(batch_scissor) = batch_scissor
            .unwrap_or(scissors.full)
            .intersect(scissors.target)
        else {
            return;
        };
        match scissors.damage {
            Some(damage_scissors) => {
                for damage in damage_scissors {
                    if let Some(scissor) = batch_scissor.intersect(*damage) {
                        f(scissor);
                    }
                }
            }
            None => f(batch_scissor),
        }
    }

    /// Run the framebuffer-sample → Gaussian-blur → composite cycle for a
    /// single backdrop-blur boundary. Mutates `view` in-place via the
    /// composite pipeline; the caller owns the encoder lifecycle.
    ///
    /// `depth_view` is always `Some` from the main pass after Phase
    /// C.3.3 — the composite pipeline declares a depth-stencil state
    /// to match.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_backdrop_blur_composite(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        depth_view: Option<&TextureView>,
        target_texture: &wgpu::Texture,
        viewport: Size,
        job: &BackdropBlurJob,
        dest_rect: [f32; 4],
        source_rect: [f32; 4],
        radius: f32,
        scissor: ScissorRect,
    ) {
        profiling::scope!("unified::backdrop_blur_composite");
        // Acquire ping-pong scratch textures sized for the source rect.
        let key =
            self.scratch_textures
                .key(job.scratch_width, job.scratch_height, self.scratch_format);
        let scratch_a = self.scratch_textures.acquire(key);
        let scratch_b = self.scratch_textures.acquire(key);

        copy_framebuffer_rect_to_scratch(encoder, target_texture, &scratch_a, source_rect);
        self.frame_work.effect_copies += 1;

        let texel_size = [
            1.0 / scratch_a.key.width as f32,
            1.0 / scratch_a.key.height as f32,
        ];
        self.run_separable_backdrop_blur(encoder, &scratch_a, &scratch_b, texel_size, radius);

        let composite_uniforms = build_backdrop_composite_uniforms(
            viewport,
            &scratch_a,
            job,
            dest_rect,
            source_rect,
            texel_size,
            radius,
        );
        let (uniform_slot, texture_bg) =
            self.build_backdrop_composite_bind_groups(&composite_uniforms, &scratch_a);
        self.dispatch_backdrop_composite_pass(
            encoder,
            view,
            depth_view,
            uniform_slot,
            &texture_bg,
            scissor,
        );
        self.frame_work.effect_composites += 1;

        // Return scratch textures to the pool.
        self.scratch_textures.release(scratch_a);
        self.scratch_textures.release(scratch_b);
    }

    /// Run the two-pass separable Gaussian: horizontal `scratch_a →
    /// scratch_b`, then vertical `scratch_b → scratch_a`. The result
    /// lives in `scratch_a` ready for the composite step.
    fn run_separable_backdrop_blur(
        &mut self,
        encoder: &mut CommandEncoder,
        scratch_a: &ScratchTexture,
        scratch_b: &ScratchTexture,
        texel_size: [f32; 2],
        radius: f32,
    ) {
        let h_uniforms = full_screen_blur_uniforms(texel_size, radius, 0.0);
        self.run_blur_pass(
            encoder,
            "kui_backdrop_blur_h",
            scratch_a,
            scratch_b,
            &h_uniforms,
        );
        let v_uniforms = full_screen_blur_uniforms(texel_size, radius, 1.0);
        self.run_blur_pass(
            encoder,
            "kui_backdrop_blur_v",
            scratch_b,
            scratch_a,
            &v_uniforms,
        );
    }

    /// Stage the per-frame composite uniforms on the uniform ring and fetch
    /// the scratch texture's memoized texture bind group for the
    /// backdrop-blur composite pass. Pre-E9 this created a fresh texture
    /// `BindGroup` per composite per frame — N blurred panels cost N
    /// `create_bind_group` calls every frame, bypassing the frame
    /// arena; the texture group is immutable per texture lifetime, so
    /// it now lives on the [`ScratchTexture`] itself.
    fn build_backdrop_composite_bind_groups(
        &mut self,
        composite_uniforms: &BlurUniforms,
        scratch_a: &ScratchTexture,
    ) -> (UniformSlot, std::sync::Arc<wgpu::BindGroup>) {
        let uniform_slot = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::Blur,
            composite_uniforms,
        );
        let texture_bg = scratch_a.blur_texture_bind_group(
            &self.device,
            &self.blur_texture_bind_group_layout,
            &self.blur_sampler,
            &mut self.frame_work.bind_groups_created,
        );
        (uniform_slot, texture_bg)
    }

    /// Render the final composite pass that draws the blurred
    /// `scratch_a` back over `view` at the destination rect, clipped to
    /// `scissor`. `LoadOp::Load` preserves the underlying framebuffer
    /// content outside the blur region.
    fn dispatch_backdrop_composite_pass(
        &self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        depth_view: Option<&TextureView>,
        uniform_slot: UniformSlot,
        texture_bg: &wgpu::BindGroup,
        scissor: ScissorRect,
    ) {
        // The composite_pipeline declares a depth-stencil state, so
        // this pass attaches one with `LoadOp::Load` to preserve the
        // depth written by the surrounding main pass. The `Option` is
        // kept on the parameter for symmetry with the offscreen pass
        // helpers, but in practice the main-pass path always passes
        // `Some`.
        let depth_stencil_attachment =
            depth_view.map(|view| wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kui_backdrop_blur_composite_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let (uniforms, offset) = self.uniform_ring.bind(uniform_slot);
        pass.set_pipeline(self.blur_composite_pipeline_for_variant());
        bind_uniforms(&mut pass, 0, uniforms, offset);
        pass.set_bind_group(1, texture_bg, &[]);
        pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
        pass.draw(0..6, 0..1);
        metrics().inc_render_draw_calls(1);
    }

    /// Resolve [`blur_composite_variant`] to the matching blur
    /// composite pipeline object (audit E3). Mirrors the
    /// `raster_cache_composite_variant` selection for promoted
    /// boundaries (audit D5).
    fn blur_composite_pipeline_for_variant(&self) -> &wgpu::RenderPipeline {
        match blur_composite_variant() {
            PipelineVariant::DepthNoop => &self.composite_pipeline_no_depth,
            PipelineVariant::Translucent | PipelineVariant::Opaque => &self.composite_pipeline,
        }
    }

    // ---------- dispatch path (formerly render_passes_v2.rs) ----------
    //
    // After Phase C.3.3 the gated v1 dispatch path is gone and what was
    // `render_source_v2` is the sole dispatch body. The function name
    // is retained so a reader following call-site chains lands on the
    // same identifier the pre-C.3.3 history references.

    /// Dispatch entry point. Runs occlusion → batch_sort → draw_order,
    /// tessellates the resulting batches into per-batch coalesced
    /// [`DrawBatch::Geometry`] records with per-vertex depth populated
    /// from `batch.depths`, then hands off to
    /// [`Self::run_main_passes_with_backdrop_blur`].
    ///
    /// `render_source` (the public façade) materializes a
    /// `PrimitiveSource` into `&[Primitive]` if needed and calls this
    /// directly.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn render_source_v2(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        target_texture: &wgpu::Texture,
        primitives: &[Primitive],
        viewport: Size,
        scale_factor: f32,
        damage_rects: Option<&[Rect]>,
        boundary_slices: &[BoundarySlice],
    ) {
        profiling::scope!("unified::render_source_v2");

        // Advance the per-frame bump arena ring (Phase B.2). The slot
        // at `frame_index % 4` had its last write 4 frames ago — well
        // past GPU retirement, so it's safe to reuse without fences.
        // All `frame_arena_pool::alloc_*` calls below land in the
        // freshly-reset slot.
        self.frame_arena_pool.begin_frame();
        self.reset_frame_work();
        // The population budget's clock: the render stage's start when
        // the compositor handed one over (PF-15), else this frame's own
        // start, which is the only case that reads the clock here.
        self.population_gate.begin_frame(std::time::Instant::now);
        // Populations are open again, if the frame before this one closed
        // them by exhausting the boundary buffers. That frame is
        // submitted (a renderer's frames cannot share a submission: each
        // rewrites the dynamic vertex buffers from offset zero), so bytes
        // copied from here on land after its batches have drawn. This
        // does not wait for `finalize_frame`: a caller that only renders
        // never calls it.
        self.boundary_populations_closed = false;
        // For the same reason the blocks that frame kept for its batches
        // go back to their allocators now.
        for blocks in self.retired_boundary_blocks.drain(..) {
            self.boundary_buffers.free_blocks(&blocks);
        }
        // A frame hands its copies to its encoder or drops what it
        // populated, so none is queued here. One that is belongs to a
        // population no encoder took, and its entry names blocks that
        // hold nothing.
        self.drop_populations_without_copies();
        // So does the entry of a population whose encoder the device
        // rejected, though its copies were recorded.
        self.drop_boundary_entries_after_a_gpu_error();
        // A user pipeline that was pending may have landed since the last
        // frame.
        self.poll_pending_user_pipelines();
        self.update_viewport_uniforms(viewport);
        {
            // Atlas preparation may mutate the atlas (clear /
            // defragment / grow), which would shift UVs of
            // already-cached sprites. Run it before sampling
            // `atlas.generation()` for the cache version.
            profiling::scope!("unified::prepare_atlases");
            self.prepare_text_atlas_source(primitives, scale_factor);
            self.prepare_image_atlas_source(primitives, scale_factor);
        }
        let cache_version = self.invalidate_stale_boundary_cache(viewport, scale_factor);

        // Step 1: occlusion cull. Skipped when boundary slices are
        // present — slice ranges are indices into the ORIGINAL
        // `primitives` array; remove_occluded compacts the array and
        // would invalidate those indices. Re-mapping is possible but
        // not worth the complexity for C.1.2 (boundary-heavy workloads
        // tend not to benefit from occlusion anyway, since each slice
        // is its own small subtree).
        //
        // Audit E6: both arms used to deep-clone the full display list
        // (`primitives.to_vec()`) — recursive Group child Vecs, text
        // Strings, path command lists — every frame, on the render
        // thread. Now the boundary arm borrows outright and
        // `remove_occluded` returns `Cow::Borrowed` unless it actually
        // dropped something; only a frame with real occlusion pays for
        // (and only clones) the kept subset.
        let pruned: Cow<'_, [Primitive]> = if boundary_slices.is_empty() {
            occlusion::remove_occluded(primitives)
        } else {
            Cow::Borrowed(primitives)
        };
        // `remove_occluded` returns an owned stream only when it dropped
        // something.
        if let Cow::Owned(kept) = &pruned {
            self.frame_work.occlusion_culled = (primitives.len() - kept.len()) as u64;
        }

        // Step 2: batch + depth slots. Boundary slices flow through
        // as `BatchKind::BoundarySlice` hard barriers; their cached
        // vertex data is dispatched at step 4 via the existing
        // `try_handle_boundary_slice` helper.
        //
        // Phase C.1.3.5: `_flat` returns a parallel `flat_prims` slice
        // whose entries match `batch_sort`'s next_idx-based indices.
        // Dispatch resolves every `batch.primitives[i]` against
        // `flat_prims` (not `pruned`) so primitives nested inside
        // non-effect Groups are reachable. Without this, any stream
        // with a multi-child unclipped Group panics with "index out
        // of bounds" on the first child whose flat index exceeds
        // pruned.len().
        let (batches_in, flat_prims) =
            batch_sort::batch_primitives_with_depth_and_boundaries_flat(&pruned, boundary_slices);

        // Step 3: opaque-reverse / translucent-stable resolve.
        let new_batches = draw_order::resolve_draw_order(batches_in);

        // Step 4: tessellate per-batch, coalescing into one
        // `DrawBatch::Geometry` per batch_sort batch. Composite /
        // singleton primitives fall through to the per-primitive
        // helpers (they still emit one composite batch each).
        let mut scratch = self.take_scratch_buffers();
        let white_uv = self.atlas.white_uv();
        let mut clip_stack: Vec<[f32; 4]> = Vec::new();
        for batch in &new_batches {
            match batch.kind {
                BatchKind::ClipOpen { clip, .. } => {
                    let ClipShape::Rect(rect) = clip;
                    clip_stack.push(physical_clip(rect, scale_factor));
                }
                BatchKind::ClipClose { .. } => {
                    clip_stack.pop();
                }
                BatchKind::BoundarySlice { boundary_idx } => {
                    let clip_rect = clip_stack.last().copied().unwrap_or(UnifiedVertex::NO_CLIP);
                    self.dispatch_boundary_slice_v2(
                        &boundary_slices[boundary_idx],
                        &pruned,
                        clip_rect,
                        scale_factor,
                        viewport,
                        white_uv,
                        cache_version,
                        &mut scratch,
                    );
                }
                BatchKind::EffectGroup { prim_idx } => {
                    // Group-with-effect: dispatch via
                    // `tessellate_one_primitive`, which routes through
                    // `tessellate_group_primitive` and the matching
                    // `tess_*_group` helper for the effect (Blur,
                    // Composite, Shader, Mask, etc.). That helper
                    // renders the children to a scratch texture and
                    // pushes ONE composite quad into
                    // `scratch.batches`.
                    //
                    // The composite quad goes through its own
                    // `DrawBatch::*Composite` flavor (not a
                    // `DrawBatch::Geometry`), so it can't coalesce
                    // with surrounding batches. That's intrinsic to
                    // scratch-pass compositing.
                    let clip_rect = clip_stack.last().copied().unwrap_or(UnifiedVertex::NO_CLIP);
                    // Phase C.1.3.5: resolve against `flat_prims`,
                    // not `pruned`. The marker's `prim_idx` was
                    // assigned by `batch_sort`'s depth-first counter,
                    // which descends through non-effect Groups.
                    self.dispatch_effect_group_v2(
                        flat_prims[prim_idx],
                        clip_rect,
                        scale_factor,
                        viewport,
                        white_uv,
                        cache_version,
                        &mut scratch,
                    );
                }
                BatchKind::Normal | BatchKind::Singleton => {
                    let clip_rect = clip_stack.last().copied().unwrap_or(UnifiedVertex::NO_CLIP);
                    // Phase C.1.3.5: resolve against `flat_prims`,
                    // not `pruned`. `batch.primitives` carries
                    // depth-first flat indices assigned during
                    // `batch_sort`'s recursion through non-effect
                    // Groups; those indices can exceed `pruned.len()`
                    // whenever a Group has multiple children.
                    self.emit_v2_batch(
                        batch,
                        &flat_prims,
                        clip_rect,
                        scale_factor,
                        viewport,
                        white_uv,
                        cache_version,
                        &mut scratch,
                    );
                }
            }
        }

        // Skip the frame only when there is literally nothing to draw.
        if scratch.batches.is_empty() {
            metrics().record_render(
                primitives.len() as u64,
                0,
                0,
                std::mem::size_of::<Uniforms>() as u64,
            );
            self.discard_pending_offscreen_jobs();
            self.return_scratch_buffers(scratch);
            self.uniform_ring.discard();
            self.flush_frame_work();
            return;
        }
        self.record_non_empty_render_metrics(primitives.len(), &scratch);

        let Some(full_scissor) = ScissorRect::from_viewport(viewport) else {
            self.discard_pending_offscreen_jobs();
            self.return_scratch_buffers(scratch);
            self.uniform_ring.discard();
            self.flush_frame_work();
            return;
        };
        let damage_scissors = compute_damage_scissors(viewport, damage_rects, full_scissor);

        self.ensure_buffer_capacities(&scratch);
        self.upload_line_aa_uniforms(viewport);
        self.upload_vertex_buffers(&scratch);
        self.encode_population_copies(encoder);
        self.run_main_passes_with_backdrop_blur(
            encoder,
            view,
            target_texture,
            viewport,
            &scratch.batches,
            full_scissor,
            damage_scissors.as_deref(),
        );

        self.return_scratch_buffers(scratch);
        // The passes have encoded, so every uniform the frame stages is on
        // the ring. A queue write lands at the start of the next submission,
        // before its command buffers run, and `encoder` is submitted no
        // earlier than that, so the frame's passes read what is written
        // here. The returns before the passes, with no pass to read what
        // the frame staged, discard it instead. So the next frame, which
        // stages into another arena, starts with nothing staged.
        self.uniform_ring.flush(&self.queue, &self.frame_arena_pool);
        self.flush_frame_work();
    }

    /// Tessellate one batch_sort batch into the scratch buffers,
    /// patching per-vertex depth from `batch.depths`, and emit ONE
    /// coalesced `DrawBatch::Geometry`.
    ///
    /// Singleton primitives (BackdropBlur, Shader) and StaticGraphic
    /// pass through to the per-primitive tessellation helper — they
    /// push their own composite batches, with no draw-call coalescing.
    /// Phase C.2.1 threads depth into the StaticGraphic composite via
    /// its uniform buffer (patched after `tessellate_one_primitive`
    /// returns); Phase C.2.2 does the same for user Shader primitives
    /// (which are always Singletons per `barrier_kind_for`).
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn emit_v2_batch(
        &mut self,
        batch: &BatchSortBatch,
        prims: &[&Primitive],
        clip_rect: [f32; 4],
        scale_factor: f32,
        viewport: Size,
        white_uv: [f32; 2],
        cache_version: CacheVersion,
        scratch: &mut FrameScratch,
    ) {
        // Singletons and Image-tier batches that include composite
        // primitives (StaticGraphic, BackdropBlur, Shader) take the
        // per-primitive tessellate path. That path pushes one bespoke
        // composite-flavored `DrawBatch` per primitive — no draw-call
        // coalescing, but the wiring is preserved.
        //
        // Phase C.2.2: the explicit `PipelineTier::Shader` arm is gone
        // since `BatchKind::Singleton` already routes Shader primitives
        // here (their `barrier_kind_for` is `Some(Singleton)`); the
        // Shader depth gets patched onto the just-pushed `ShaderPaintJob`
        // below, into its staged engine uniform, so the quad is drawn at
        // the resolved per-primitive depth.
        let needs_per_primitive_path = matches!(batch.kind, BatchKind::Singleton)
            || batch.key.pipeline == PipelineTier::Backdrop;

        if needs_per_primitive_path {
            for (pos, &p_idx) in batch.primitives.iter().enumerate() {
                let primitive = prims[p_idx];
                let depth = batch.depths.get(pos).copied().unwrap_or(0.0);
                // Phase C.2.2: Shader primitives carry depth through
                // the engine uniform. After `tessellate_one_primitive`
                // returns, patch the resolved depth into the just-pushed
                // job's staged engine uniform. Mirrors C.2.1's
                // StaticGraphic count-before/count-after safety check
                // (`tessellate_shader_paint` short-circuits when the
                // shader pipeline isn't ready, so the push may not
                // happen — without the count check we'd silently
                // overwrite an earlier job's depth).
                let shader_paint_jobs_before = if matches!(primitive, Primitive::Shader(_)) {
                    self.scratch_shader_paint_jobs.len()
                } else {
                    0
                };
                self.tessellate_one_primitive(
                    primitive,
                    white_uv,
                    scale_factor,
                    clip_rect,
                    viewport,
                    &mut scratch.vertices,
                    &mut scratch.rounded_rect_vertices,
                    &mut scratch.line_aa_vertices,
                    &mut scratch.path_aa_vertices,
                    &mut scratch.indices,
                    &mut scratch.batches,
                    cache_version,
                );
                if matches!(primitive, Primitive::Shader(_))
                    && self.scratch_shader_paint_jobs.len() > shader_paint_jobs_before
                {
                    self.patch_shader_paint_job_depth(depth);
                }
            }
            return;
        }

        // Detect when a Normal batch contains StaticGraphic primitives;
        // these also need the composite-batch path even though their
        // `pipeline_for` classifies as Image (batch_sort co-locates them
        // with Image, but the renderer needs to push a
        // `StaticGraphicComposite` not a `Geometry`).
        //
        // Phase C.2.1: after each `tessellate_one_primitive` push the
        // StaticGraphic's depth slot through to the just-added
        // `StaticGraphicJob` so the composite quad lands at the
        // correct z (the WGSL vertex shader reads `uniforms.depth`).
        let any_composite_in_batch = batch.primitives.iter().any(|&i| {
            matches!(
                prims[i],
                Primitive::StaticGraphic(_) | Primitive::BackdropBlur(_) | Primitive::Shader(_)
            )
        });
        if any_composite_in_batch {
            for (pos, &p_idx) in batch.primitives.iter().enumerate() {
                let primitive = &prims[p_idx];
                let depth = batch.depths.get(pos).copied().unwrap_or(0.0);
                // Patch the per-job depth only when `tessellate_static_graphic`
                // actually pushed a new job. `static_graphic_resolve_plan`
                // returns `None` (and the helper early-returns without
                // pushing) for degenerate inputs — without the
                // `before`/`after` count check, we'd silently overwrite the
                // PREVIOUS job's depth with this primitive's depth.
                let static_graphic_jobs_before = if matches!(primitive, Primitive::StaticGraphic(_))
                {
                    self.scratch_static_graphic_jobs.len()
                } else {
                    0
                };
                self.tessellate_one_primitive(
                    primitive,
                    white_uv,
                    scale_factor,
                    clip_rect,
                    viewport,
                    &mut scratch.vertices,
                    &mut scratch.rounded_rect_vertices,
                    &mut scratch.line_aa_vertices,
                    &mut scratch.path_aa_vertices,
                    &mut scratch.indices,
                    &mut scratch.batches,
                    cache_version,
                );
                if matches!(primitive, Primitive::StaticGraphic(_))
                    && self.scratch_static_graphic_jobs.len() > static_graphic_jobs_before
                    && let Some(job) = self.scratch_static_graphic_jobs.last_mut()
                {
                    job.depth = depth;
                }
            }
            return;
        }

        // Geometry batch coalescing path:
        //   - All member primitives share the same `(pipeline, scissor,
        //     opacity)` triple (batch_sort gates pipeline + opacity
        //     directly; scissor is fixed by the active clip layer).
        //   - Tessellate each primitive, capturing the emitted vertex
        //     range so we can patch its `.depth` field. Capture index
        //     range so we know what to draw.
        //   - Push ONE coalesced `DrawBatch::Geometry` covering the
        //     batch's full index range.
        let start_index = scratch.indices.len() as u32;
        let start_unified_v = scratch.vertices.len();
        let start_rr_v = scratch.rounded_rect_vertices.len();
        let start_line_v = scratch.line_aa_vertices.len();
        let start_path_v = scratch.path_aa_vertices.len();

        let mut last_unified_v = start_unified_v;
        let mut last_rr_v = start_rr_v;
        let mut last_line_v = start_line_v;
        let mut last_path_v = start_path_v;

        for (pos, &p_idx) in batch.primitives.iter().enumerate() {
            let primitive = prims[p_idx];
            let depth = batch.depths.get(pos).copied().unwrap_or(0.0);

            self.tessellate_primitive(
                primitive,
                white_uv,
                scale_factor,
                clip_rect,
                &mut scratch.vertices,
                &mut scratch.rounded_rect_vertices,
                &mut scratch.line_aa_vertices,
                &mut scratch.path_aa_vertices,
                &mut scratch.indices,
            );

            // Patch the `.depth` field on every vertex this primitive
            // just emitted. The per-batch buffer is shared across all
            // primitives in the batch, but each primitive emits to
            // exactly one of {unified, rounded_rect, line_aa, path_aa}.
            for v in &mut scratch.vertices[last_unified_v..] {
                v.depth = depth;
            }
            for v in &mut scratch.rounded_rect_vertices[last_rr_v..] {
                v.depth = depth;
            }
            for v in &mut scratch.line_aa_vertices[last_line_v..] {
                v.depth = depth;
            }
            for v in &mut scratch.path_aa_vertices[last_path_v..] {
                v.depth = depth;
            }
            last_unified_v = scratch.vertices.len();
            last_rr_v = scratch.rounded_rect_vertices.len();
            last_line_v = scratch.line_aa_vertices.len();
            last_path_v = scratch.path_aa_vertices.len();
        }

        let end_index = scratch.indices.len() as u32;
        if start_index == end_index {
            return;
        }

        // Phase C.1.3.5 follow-up: pipeline mapping centralised on
        // `GeometryPipeline::from_tier` so this dispatch and the
        // scratch-pass per-primitive path in
        // `tessellate_primitive_and_push_batch` cannot drift.
        // `Backdrop` / `Shader` are already handled by the
        // per-primitive fallback above; the `None` arm is defensive.
        let Some(pipeline) = GeometryPipeline::from_tier(batch.key.pipeline) else {
            return;
        };

        DrawBatch::push(
            &mut scratch.batches,
            pipeline,
            clip_rect,
            viewport,
            batch.key.is_opaque,
            start_index,
            end_index,
        );
    }

    /// Dispatch a single boundary slice through `try_handle_boundary_slice`.
    ///
    /// The helper appends `DrawBatch::BoundaryGeometry` records pointing
    /// at retained slot ranges (cache hit with an entry), or tessellates
    /// the slice afresh and retains the result for next frame when the
    /// upload fits the frame budget (V1-D18). Either path leaves the
    /// scratch buffers in a consistent state for the dispatch loop
    /// downstream. The helper returns `false` when the slice is
    /// non-cacheable (contains Group / StaticGraphic / Shader /
    /// BackdropBlur, or is one clip group that has drifted, PF-8) or is
    /// not a cache hit; this method then draws the slice uncached, by
    /// per-primitive tessellation over its range.
    ///
    /// The uncached draw honours the slice's `replay_delta` as the
    /// replay does: a cache-hit slice's primitives sit where the
    /// boundary was captured, and the delta is how far it has moved
    /// since.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_boundary_slice_v2(
        &mut self,
        slice: &BoundarySlice,
        prims: &[Primitive],
        clip_rect: [f32; 4],
        scale_factor: f32,
        viewport: Size,
        white_uv: [f32; 2],
        cache_version: CacheVersion,
        scratch: &mut FrameScratch,
    ) {
        let handled = self.try_handle_boundary_slice(
            slice,
            prims,
            white_uv,
            scale_factor,
            clip_rect,
            viewport,
            &mut scratch.vertices,
            &mut scratch.rounded_rect_vertices,
            &mut scratch.line_aa_vertices,
            &mut scratch.path_aa_vertices,
            &mut scratch.indices,
            &mut scratch.batches,
            cache_version,
        );
        if !handled {
            // Non-cacheable slice (contains groups, static graphics,
            // shaders or backdrop blurs) or a not-yet-cached animated
            // slice — drive primitives through the per-primitive
            // tessellator. Each `tessellate_one_primitive` call pushes
            // its own batch(es) into scratch.batches; downstream
            // dispatch handles them exactly as it would non-slice
            // content. (A cache-hit slice of plain geometry never gets
            // here: `try_handle_boundary_slice` draws it itself, also
            // when its population is deferred, V1-D18.)
            //
            // Phase C.1.2.5: same reasoning as the tessellation in
            // `try_handle_boundary_slice` — the per-primitive
            // tessellator writes `depth = 0.0` placeholders that would
            // be depth-rejected under the `GreaterEqual` test. Set the
            // renderer-level `tessellating_boundary_slice_no_depth`
            // flag so `tessellate_primitive_and_push_batch` tags its
            // emitted Geometry batches `no_depth = true` (which also
            // prevents them from coalescing into a surrounding
            // pre-slice batch that carries the wrong depth-test
            // variant). The dispatcher binds the depth-noop pipeline
            // variant for these batches.
            let prev_no_depth_flag =
                std::mem::replace(&mut self.tessellating_boundary_slice_no_depth, true);
            // Whatever this arm draws is tessellated where it belongs,
            // so its batches bind the frame's own uniform. Say so here
            // instead of trusting whichever slice drew last to have put
            // the field back (PF-10): a leftover override would move
            // the primitives a second time.
            self.tessellating_boundary_slice_uniform_override = None;
            let body = &prims[slice.start..slice.end];
            match slice.replay_delta {
                // A drifted slice the boundary path does not draw: its
                // body holds a group or a composite. Those place
                // scissors, scratch jobs and composite quads on the
                // CPU, where the replay's `origin_offset` uniform
                // cannot reach, so move the primitives themselves. The
                // delta is world-side, like that uniform: it wraps a
                // primitive's own stored transform. `RepaintBoundary`
                // sends a delta only for a root-level cache-hit slice,
                // so there is no clip wrapper here that would have to
                // stay in place: a clip group in the body, also one
                // that is the whole body (PF-8), is content and moves
                // with it.
                Some(delta) => {
                    for primitive in body {
                        self.tessellate_uncached_slice_primitive(
                            &primitive.pre_transformed(&delta),
                            clip_rect,
                            scale_factor,
                            viewport,
                            white_uv,
                            cache_version,
                            scratch,
                        );
                    }
                }
                None => {
                    for primitive in body {
                        self.tessellate_uncached_slice_primitive(
                            primitive,
                            clip_rect,
                            scale_factor,
                            viewport,
                            white_uv,
                            cache_version,
                            scratch,
                        );
                    }
                }
            }
            self.tessellating_boundary_slice_no_depth = prev_no_depth_flag;
        }
    }

    /// Tessellate one primitive of a boundary slice that is drawn
    /// uncached into the frame's scratch buffers.
    #[allow(clippy::too_many_arguments)]
    fn tessellate_uncached_slice_primitive(
        &mut self,
        primitive: &Primitive,
        clip_rect: [f32; 4],
        scale_factor: f32,
        viewport: Size,
        white_uv: [f32; 2],
        cache_version: CacheVersion,
        scratch: &mut FrameScratch,
    ) {
        self.tessellate_one_primitive(
            primitive,
            white_uv,
            scale_factor,
            clip_rect,
            viewport,
            &mut scratch.vertices,
            &mut scratch.rounded_rect_vertices,
            &mut scratch.line_aa_vertices,
            &mut scratch.path_aa_vertices,
            &mut scratch.indices,
            &mut scratch.batches,
            cache_version,
        );
    }

    /// Dispatch a single `Primitive::Group` carrying a `GroupEffect`
    /// through the scratch-pass + composite-quad helpers.
    ///
    /// Phase C.1.3: the `EffectGroup` marker in `batch_sort` carries
    /// the flat index of the group in the outer primitive slice; the
    /// dispatcher resolves the primitive and routes it through
    /// `tessellate_one_primitive`, which in turn dispatches to
    /// `tessellate_group_primitive` and the matching `tess_*_group`
    /// helper (Blur / Composite / Shader / Mask / VectorSupersample).
    ///
    /// Each helper:
    ///   1. recursively tessellates the group's children into the
    ///      shared scratch vertex/index buffers (translated so the
    ///      group origin lands at scratch (0, 0));
    ///   2. pushes a scratch job (`BlurJob`, `ShaderEffectJob`, etc.)
    ///      onto the renderer's per-frame job list — the dispatcher
    ///      executes these scratch passes before the main pass;
    ///   3. pushes ONE composite `DrawBatch` onto `scratch.batches`
    ///      (e.g. `DrawBatch::push_blur_composite`,
    ///      `push_shader_effect_composite`). That composite quad
    ///      samples the scratch texture and blits it into the main
    ///      pass at the right position.
    ///
    /// The composite batch is a `BlurComposite` /
    /// `ShaderEffectComposite` flavor — not a `Geometry` — so it
    /// can't coalesce with surrounding batches. That's intrinsic to
    /// scratch-pass compositing.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_effect_group_v2(
        &mut self,
        primitive: &Primitive,
        clip_rect: [f32; 4],
        scale_factor: f32,
        viewport: Size,
        white_uv: [f32; 2],
        cache_version: CacheVersion,
        scratch: &mut FrameScratch,
    ) {
        debug_assert!(
            matches!(primitive, Primitive::Group(g) if g.effect.is_some()),
            "EffectGroup marker resolved to a non-group or no-effect group; \
             batch_sort's prim_idx no longer matches the outer slice"
        );
        self.tessellate_one_primitive(
            primitive,
            white_uv,
            scale_factor,
            clip_rect,
            viewport,
            &mut scratch.vertices,
            &mut scratch.rounded_rect_vertices,
            &mut scratch.line_aa_vertices,
            &mut scratch.path_aa_vertices,
            &mut scratch.indices,
            &mut scratch.batches,
            cache_version,
        );
    }

    /// Phase C.2.2: patch the most recently pushed `ShaderPaintJob`'s
    /// depth into its staged engine uniform so the user shader's vertex
    /// output `position.z` matches `batch_sort`'s per-primitive depth
    /// slot.
    ///
    /// Called from `emit_v2_batch` immediately after a Shader primitive
    /// goes through `tessellate_one_primitive` (which pushed a job with
    /// `depth: 0.0` and staged its engine uniform at that depth). The
    /// ring rewrites the slot's staged bytes, which the frame's flush
    /// writes after the passes have encoded, so the GPU only ever sees
    /// the patched depth and no second uniform or bind group is made.
    /// Caller must guarantee the count grew — the helper patches
    /// `last_mut()` and would corrupt the previous job otherwise.
    fn patch_shader_paint_job_depth(&mut self, depth: f32) {
        let Some(job) = self.scratch_shader_paint_jobs.last_mut() else {
            return;
        };
        job.depth = depth;
        self.uniform_ring.patch(
            job.engine_slot,
            &ShaderEngineUniforms {
                dest_rect_ndc: job.dest_rect_ndc,
                uv_rect: job.uv_rect,
                depth,
                _padding: [0.0; 3],
            },
        );
    }
}

/// Copy the framebuffer's `source_rect` (in pixel coords) into the
/// top-left corner of `scratch_a`, clamping the copy extent so it does
/// not exceed the scratch texture's quantised dimensions.
fn copy_framebuffer_rect_to_scratch(
    encoder: &mut CommandEncoder,
    target_texture: &wgpu::Texture,
    scratch_a: &ScratchTexture,
    source_rect: [f32; 4],
) {
    let src_w = (source_rect[2] - source_rect[0]).round().max(1.0) as u32;
    let src_h = (source_rect[3] - source_rect[1]).round().max(1.0) as u32;
    let copy_width = src_w.min(scratch_a.key.width);
    let copy_height = src_h.min(scratch_a.key.height);
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: target_texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: source_rect[0].round().max(0.0) as u32,
                y: source_rect[1].round().max(0.0) as u32,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyTextureInfo {
            texture: &scratch_a.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width: copy_width,
            height: copy_height,
            depth_or_array_layers: 1,
        },
    );
}

/// Build the composite-pass uniforms that map the destination rect (in
/// viewport pixel coords) onto the source-rect sub-region of
/// `scratch_a`. Carries the job's `corner_radii_px` so the composite
/// shader can mask the rounded corner of the blurred region.
fn build_backdrop_composite_uniforms(
    viewport: Size,
    scratch_a: &ScratchTexture,
    job: &BackdropBlurJob,
    dest_rect: [f32; 4],
    source_rect: [f32; 4],
    texel_size: [f32; 2],
    radius: f32,
) -> BlurUniforms {
    let dest_min_ndc = [
        pixel_x_to_ndc(dest_rect[0], viewport.width),
        pixel_y_to_ndc(dest_rect[1], viewport.height),
    ];
    let dest_max_ndc = [
        pixel_x_to_ndc(dest_rect[2], viewport.width),
        pixel_y_to_ndc(dest_rect[3], viewport.height),
    ];
    let uv_offset_x = (dest_rect[0] - source_rect[0]) / scratch_a.key.width as f32;
    let uv_offset_y = (dest_rect[1] - source_rect[1]) / scratch_a.key.height as f32;
    let uv_size_x = (dest_rect[2] - dest_rect[0]) / scratch_a.key.width as f32;
    let uv_size_y = (dest_rect[3] - dest_rect[1]) / scratch_a.key.height as f32;
    let dest_width_px = dest_rect[2] - dest_rect[0];
    let dest_height_px = dest_rect[3] - dest_rect[1];
    BlurUniforms {
        texel_size,
        radius,
        direction: 0.0,
        dest_min_ndc,
        dest_max_ndc,
        uv_min: [uv_offset_x, uv_offset_y],
        uv_max: [uv_offset_x + uv_size_x, uv_offset_y + uv_size_y],
        corner_radii_px: job.corner_radii_px,
        dest_size_px: [dest_width_px, dest_height_px],
        _pad: [0.0; 2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Rect, Size};

    // ---------- E9(a): index-buffer bind keyed by source ----------

    /// The index buffer depends only on the buffer source. Pipeline
    /// transitions within one source must not re-bind it; source
    /// transitions (and the first dispatch of a pass) must.
    #[test]
    fn index_rebind_fires_exactly_on_source_transitions() {
        let mut state = PassDrawState {
            pipeline: None,
            source: None,
            boundary_uniform_override: BoundaryOverrideState::Unknown,
            draw_calls: 0,
            effect_composites: 0,
            uniforms: SlotZeroUniforms::default(),
        };
        // Fresh pass: nothing bound — both sources need a bind.
        assert!(state.needs_index_rebind(BufferSource::Dynamic));
        assert!(state.needs_index_rebind(BufferSource::Boundary));

        // First dynamic dispatch binds; subsequent dynamic dispatches
        // (regardless of pipeline churn, which PassDrawState tracks
        // separately) must not.
        state.source = Some(BufferSource::Dynamic);
        state.pipeline = Some(BoundPipeline {
            kind: PipelineKind::Unified,
            variant: PipelineVariant::Opaque,
        });
        assert!(!state.needs_index_rebind(BufferSource::Dynamic));
        state.pipeline = Some(BoundPipeline {
            kind: PipelineKind::RoundedRect,
            variant: PipelineVariant::Translucent,
        });
        assert!(
            !state.needs_index_rebind(BufferSource::Dynamic),
            "pipeline-only transition must not re-bind the index buffer"
        );

        // Switching to boundary requires the boundary index buffer …
        assert!(state.needs_index_rebind(BufferSource::Boundary));
        state.source = Some(BufferSource::Boundary);
        assert!(!state.needs_index_rebind(BufferSource::Boundary));
        // … and switching back requires the dynamic one again.
        assert!(state.needs_index_rebind(BufferSource::Dynamic));
    }

    fn viewport_800x600() -> Size {
        Size::new(800.0, 600.0)
    }

    fn full_scissor_800x600() -> ScissorRect {
        ScissorRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        }
    }

    #[test]
    fn none_damage_returns_none() {
        let result = compute_damage_scissors(viewport_800x600(), None, full_scissor_800x600());
        assert!(result.is_none());
    }

    /// Audit D5 pin: promoted-boundary raster composites must dispatch
    /// through the DepthNoop static-graphic variant. The composite
    /// quad's uniform depth is a placeholder (0.0), so the GreaterEqual
    /// variants depth-reject it against any opaque primitive that wrote
    /// a positive depth this frame — stable boundaries would vanish
    /// exactly when the promotion optimization kicks in (regression
    /// pixel test:
    /// `kui-test/tests/pixels.rs::promoted_boundary_raster_composite_paints_over_opaque_content`).
    #[test]
    fn raster_cache_composites_select_the_depth_noop_variant() {
        assert_eq!(raster_cache_composite_variant(), PipelineVariant::DepthNoop);
    }

    /// Audit E3 pin: group-blur and backdrop-blur composite quads must
    /// dispatch through the DepthNoop composite variant. `vs_composite`
    /// hard-codes `position.z = 0.0` (no depth field in
    /// `BlurUniforms`), so the GreaterEqual variant depth-rejects the
    /// quad against any opaque primitive that wrote a positive depth
    /// this frame — frosted panels vanish over opaque content
    /// (regression pixel tests:
    /// `kui-test/tests/pixels.rs::backdrop_blur_panel_blurs_over_opaque_content`,
    /// `kui-test/tests/pixels.rs::blur_group_composites_over_opaque_content`).
    #[test]
    fn blur_composites_select_the_depth_noop_variant() {
        assert_eq!(blur_composite_variant(), PipelineVariant::DepthNoop);
    }

    /// Companion pin: boundary-slice geometry replays (the `no_depth`
    /// flag) take the same DepthNoop route — the raster composite and
    /// the geometry replay must never diverge in depth behavior, or a
    /// boundary would flicker between visible and depth-rejected at the
    /// promotion edge.
    #[test]
    fn no_depth_batches_select_the_depth_noop_variant() {
        assert_eq!(variant_for_batch(false, true), PipelineVariant::DepthNoop);
        assert_eq!(
            variant_for_batch(true, true),
            PipelineVariant::DepthNoop,
            "no_depth must override the opacity classification",
        );
    }

    #[test]
    fn few_small_disjoint_rects_returns_per_rect_scissors() {
        // K=2 ≤ MAX_DAMAGE_SCISSORS=4: per-rect path, no collapse.
        let rects = vec![
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            Rect::from_xywh(200.0, 200.0, 50.0, 50.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert_eq!(
            scissors.len(),
            2,
            "K≤threshold small rects must produce 2 scissors"
        );
    }

    #[test]
    fn exactly_max_rects_does_not_collapse() {
        // K=4 == MAX_DAMAGE_SCISSORS: the strict `>` must not collapse here
        // (guards against an off-by-one regression to `>=`).
        let rects = vec![
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(100.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(200.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(300.0, 0.0, 10.0, 10.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert_eq!(scissors.len(), 4, "K==threshold must not collapse");
    }

    #[test]
    fn more_than_max_rects_collapses_to_union_bbox() {
        // 5 small disjoint rects > MAX_DAMAGE_SCISSORS=4 → collapse to 1.
        let rects = vec![
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(100.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(200.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(300.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(400.0, 0.0, 10.0, 10.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert_eq!(scissors.len(), 1, "K>threshold must collapse to 1 scissor");
        // Union bbox: left=0, top=0, right=410, bottom=10 → width=410, height=10.
        let s = scissors[0];
        assert_eq!(s.x, 0);
        assert_eq!(s.y, 0);
        assert_eq!(s.width, 410);
        assert_eq!(s.height, 10);
    }

    #[test]
    fn few_rects_covering_large_fraction_collapses_to_union_bbox() {
        // 2 rects (≤ threshold) but together they cover > 60% of 800×600=480000 px.
        // Each: 400×400 = 160000, union 800×400 = 320000 (not 60% on their own).
        // Use two rects whose union bbox = 800×400 = 320000 / 480000 ≈ 66.7% > 0.6.
        let rects = vec![
            Rect::from_xywh(0.0, 0.0, 400.0, 400.0),
            Rect::from_xywh(400.0, 0.0, 400.0, 400.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert_eq!(
            scissors.len(),
            1,
            "union > 60% of viewport must collapse to 1 scissor"
        );
        // Union: left=0, top=0, right=800, bottom=400.
        let s = scissors[0];
        assert_eq!(s.x, 0);
        assert_eq!(s.y, 0);
        assert_eq!(s.width, 800);
        assert_eq!(s.height, 400);
    }

    /// Every pair of emitted scissors must be pixel-disjoint, and the
    /// union of their pixels must equal the union of the input rects'
    /// pixels. Rasterizes both sets into a coverage grid.
    fn assert_disjoint_and_covers(scissors: &[ScissorRect], expect_pixels: &[ScissorRect]) {
        for (i, a) in scissors.iter().enumerate() {
            for b in &scissors[i + 1..] {
                assert_eq!(
                    a.intersect(*b),
                    None,
                    "scissors {a:?} and {b:?} overlap — translucent content \
                     under both would be composited twice"
                );
            }
        }
        let mut covered = std::collections::HashSet::new();
        for s in scissors {
            for y in s.y..s.bottom() {
                for x in s.x..s.right() {
                    covered.insert((x, y));
                }
            }
        }
        let mut expected = std::collections::HashSet::new();
        for s in expect_pixels {
            for y in s.y..s.bottom() {
                for x in s.x..s.right() {
                    expected.insert((x, y));
                }
            }
        }
        assert_eq!(
            covered, expected,
            "disjoint decomposition must preserve exact damage coverage"
        );
    }

    #[test]
    fn perpendicular_thin_strips_do_not_collapse() {
        // A chart crosshair: a full-width horizontal strip crossing a
        // full-height vertical strip. K=2 ≤ MAX_DAMAGE_SCISSORS, so the
        // count part doesn't collapse. Their union bounding box spans the
        // whole 800×600 viewport (100% > 60% — the OLD union-bbox test
        // would have collapsed to a full scissor), but the covered area
        // (3200 + 2400 = 5600 px ≈ 1.2%) is far below DAMAGE_UNION_RATIO.
        // The per-rect path must be kept — not a full repaint.
        //
        // The two strips CROSS, so they cannot be dispatched as-is:
        // `run_for_scissors` would draw every batch once per scissor and
        // composite translucent content twice over the intersection.
        // The band decomposition splits them into 3 disjoint scissors
        // (vertical strip above the crossing, the full-width row, the
        // vertical strip below).
        let rects = vec![
            Rect::from_xywh(0.0, 298.0, 800.0, 4.0),
            Rect::from_xywh(398.0, 0.0, 4.0, 600.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert_eq!(
            scissors.len(),
            3,
            "perpendicular thin strips (small covered area) must not collapse \
             to a full repaint; they decompose into 3 disjoint scissors"
        );
        assert_disjoint_and_covers(
            &scissors,
            &[
                ScissorRect {
                    x: 0,
                    y: 298,
                    width: 800,
                    height: 4,
                },
                ScissorRect {
                    x: 398,
                    y: 0,
                    width: 4,
                    height: 600,
                },
            ],
        );
    }

    #[test]
    fn nested_overlapping_rects_decompose_without_duplicate_coverage() {
        // The forming-candle case: a tall halo band with a wide
        // last-price row crossing it, plus a small body rect fully
        // inside the halo band. Naive per-rect scissors would composite
        // the halo up to 3× over the shared pixels.
        let rects = vec![
            Rect::from_xywh(100.0, 50.0, 60.0, 300.0),
            Rect::from_xywh(0.0, 200.0, 800.0, 10.0),
            Rect::from_xywh(110.0, 180.0, 20.0, 60.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert!(
            scissors.len() <= MAX_DAMAGE_SCISSORS,
            "decomposition must stay within the dispatch budget, got {}",
            scissors.len()
        );
        assert_disjoint_and_covers(
            &scissors,
            &[
                ScissorRect {
                    x: 100,
                    y: 50,
                    width: 60,
                    height: 300,
                },
                ScissorRect {
                    x: 0,
                    y: 200,
                    width: 800,
                    height: 10,
                },
                ScissorRect {
                    x: 110,
                    y: 180,
                    width: 20,
                    height: 60,
                },
            ],
        );
    }

    #[test]
    fn vertically_separated_bands_with_identical_spans_stay_separate() {
        // The old/new last-price row shape: two strips with the SAME x
        // extent at different y. The band walk must not fuse them
        // across the empty band between — that would repaint (and
        // re-composite) the untouched rows in the gap.
        let scissors = vec![
            ScissorRect {
                x: 10,
                y: 0,
                width: 40,
                height: 10,
            },
            ScissorRect {
                x: 10,
                y: 20,
                width: 40,
                height: 10,
            },
        ];
        let decomposed = decompose_disjoint_scissors(&scissors);
        assert_eq!(
            decomposed, scissors,
            "bands separated by a gap must not be merged vertically"
        );
        assert_disjoint_and_covers(&decomposed, &scissors);
    }

    #[test]
    fn identical_duplicate_rects_collapse_to_one_scissor() {
        // Same rect twice — the degenerate overlap. Dispatching both
        // would composite every translucent primitive under it twice.
        let rects = vec![
            Rect::from_xywh(10.0, 20.0, 30.0, 40.0),
            Rect::from_xywh(10.0, 20.0, 30.0, 40.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert_eq!(scissors.len(), 1, "duplicate damage rects must dedup");
        assert_eq!(
            scissors[0],
            ScissorRect {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            }
        );
    }

    #[test]
    fn overlap_needing_too_many_bands_collapses_to_union_bbox() {
        // A pinwheel of 4 mutually crossing strips: the disjoint
        // decomposition needs more than MAX_DAMAGE_SCISSORS rects, so
        // the union bbox (one trivially disjoint scissor) is used.
        let rects = vec![
            Rect::from_xywh(0.0, 100.0, 800.0, 4.0),
            Rect::from_xywh(0.0, 300.0, 800.0, 4.0),
            Rect::from_xywh(100.0, 0.0, 4.0, 600.0),
            Rect::from_xywh(300.0, 0.0, 4.0, 600.0),
        ];
        let result =
            compute_damage_scissors(viewport_800x600(), Some(&rects), full_scissor_800x600());
        let scissors = result.expect("expected Some");
        assert_eq!(
            scissors.len(),
            1,
            "an over-budget decomposition must fall back to the union bbox"
        );
        assert_eq!(
            scissors[0],
            ScissorRect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            }
        );
    }

    #[test]
    fn decomposition_is_disjoint_for_random_overlapping_rect_sets() {
        // Deterministic LCG fuzz: whatever the rect set, the emitted
        // scissors are pairwise disjoint and cover exactly the input.
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as u32
        };
        for _ in 0..200 {
            let count = 2 + (next() % 3) as usize; // 2..=4 rects
            let rects: Vec<Rect> = (0..count)
                .map(|_| {
                    let x = (next() % 120) as f32;
                    let y = (next() % 90) as f32;
                    let w = 1.0 + (next() % 60) as f32;
                    let h = 1.0 + (next() % 60) as f32;
                    Rect::from_xywh(x, y, w, h)
                })
                .collect();
            let per_rect: Vec<ScissorRect> = rects
                .iter()
                .filter_map(|r| {
                    match ScissorRect::from_clip(
                        [r.left(), r.top(), r.right(), r.bottom()],
                        viewport_800x600(),
                    ) {
                        ClipScissor::Clipped(s) => Some(s),
                        ClipScissor::Unclipped => Some(full_scissor_800x600()),
                        ClipScissor::Culled => None,
                    }
                })
                .collect();
            let decomposed = decompose_disjoint_scissors(&per_rect);
            assert_disjoint_and_covers(&decomposed, &per_rect);
        }
    }
}
