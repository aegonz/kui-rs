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

use std::sync::{Arc, Mutex};
use wgpu::{
    BindGroup, BindGroupLayout, Buffer, BufferUsages, Device, Queue, RenderPipeline, TextureFormat,
};

use cosmic_text::CacheKey;
use lru::LruCache;

use crate::graphic::{GraphicFit, GraphicQuality};
use crate::layout::{EdgeInsets, Rect, Size, Transform2D};
use crate::text::{GlyphRasterCache, RasterizedGlyph, ShapedTextCache, TextSystem};

use self::pipeline_variant::PipelineVariant;
use self::pipelines::PipelineKind;
use super::types::{LineAAVertex, PathAAVertex, RoundedRectVertex, UnifiedVertex};
use super::unified_atlas::{AtlasGlyph, UnifiedAtlas};
use crate::render::{GroupEffect, Primitive, ShaderId, StaticGraphicPrimitive};

mod atlas;
mod batch_sort;
mod boundary_buffers;
mod boundary_cache;
mod boundary_raster_cache;
mod boundary_slice;
mod buffer_pool;
mod draw_order;
mod frame_arena_pool;
mod init;
mod jobs;
mod occlusion;
pub(super) mod pipeline_variant;
pub(super) mod pipelines;
mod population_gate;
mod render_passes;
mod render_stage;
mod scratch_textures;
mod shapes;
mod slot_allocator;
mod support;
mod tess_dispatch;
mod tess_groups;
mod tess_primitives;
#[cfg(any(test, feature = "test-introspection"))]
mod text_introspection;
mod uniform_ring;
mod upload_cache;
mod work_counts;

#[cfg(test)]
pub(crate) mod test_gpu_fixture;

use boundary_cache::BoundaryCacheMap;
use boundary_raster_cache::BoundaryRasterCache;
use scratch_textures::{ScratchTexture, ScratchTexturePool};
#[cfg(test)]
use support::{ClipScissor, FrameGlyph, GeometryPipeline, ScissorRect};
use support::{DrawBatch, PooledBuffer};
#[cfg(any(test, feature = "test-introspection"))]
pub use text_introspection::{PlacedGlyphImage, placed_text_glyphs};
pub use work_counts::RenderWorkCounts;

/// Pixel-snapping policy for rasterization. Generalized from the
/// original `TextRasterizationPolicy` to also cover axis-aligned
/// geometry on low-density displays (Skia/Chromium follow the same
/// pattern — quantize position when scale_factor ≤ 1.25 so LCD-AA
/// edges land on physical pixel boundaries).
///
/// `place_origin` is the established API used by the glyph atlas to
/// snap text origins. `snap_position` is the new equivalent for
/// geometry vertices — semantically identical but named to reflect
/// the intent at call sites. Both apply the same pixel-round
/// transform.
///
/// Applying `snap_position` to animated geometry produces visible
/// jitter (each frame snaps to a different integer), so it should
/// only be used for primitives known to be static or with explicit
/// opt-in. The atlas path is naturally jitter-free because glyph
/// origins move at most by a pixel per frame at human reading
/// speeds. A broader application to all axis-aligned solid rects
/// requires a static-vs-animated signal at the primitive level
/// (deferred to a Wave-B design pass).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RasterizationPolicy {
    snap_origin_to_pixel: bool,
}

/// Backwards-compatible alias. New code should reach for
/// [`RasterizationPolicy`] directly.
pub(crate) type TextRasterizationPolicy = RasterizationPolicy;

impl RasterizationPolicy {
    pub(crate) const LOW_DENSITY_MAX_SCALE_FACTOR: f32 = 1.25;

    pub(crate) fn for_scale_factor(scale_factor: f32) -> Self {
        Self {
            snap_origin_to_pixel: scale_factor.is_finite()
                && scale_factor > 0.0
                && scale_factor <= Self::LOW_DENSITY_MAX_SCALE_FACTOR,
        }
    }

    /// Snap a text origin to the pixel grid when the policy applies.
    /// Used by the glyph atlas path.
    pub(crate) fn place_origin(self, origin: (f32, f32)) -> (f32, f32) {
        self.snap_position(origin)
    }

    /// Snap a geometry vertex position to the pixel grid when the
    /// policy applies. Semantic alias of [`Self::place_origin`] for
    /// shape/line tessellation call sites.
    pub(crate) fn snap_position(self, position: (f32, f32)) -> (f32, f32) {
        if self.snap_origin_to_pixel {
            (position.0.round(), position.1.round())
        } else {
            position
        }
    }
}

/// Tag for which pipeline is bound on a render pass, so consecutive
/// batches on the same pipeline do not bind it again.
///
/// Opaque, translucent and depth-noop are distinct `RenderPipeline`s
/// (different blend, depth write and depth compare; B.5.3 / C.1.2.5), so
/// the variant is part of the tag. Composite quads name their real kind
/// and variant; no composite tag equals a geometry tag, so the geometry
/// batch after a composite binds its pipeline again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BoundPipeline {
    kind: PipelineKind,
    variant: PipelineVariant,
}

impl BoundPipeline {
    /// The tag of a geometry tier's pipeline in `variant`.
    const fn geometry(pipeline: support::GeometryPipeline, variant: PipelineVariant) -> Self {
        let kind = match pipeline {
            support::GeometryPipeline::Unified => PipelineKind::Unified,
            support::GeometryPipeline::RoundedRect => PipelineKind::RoundedRect,
            support::GeometryPipeline::LineAA => PipelineKind::LineAA,
            support::GeometryPipeline::PathAA => PipelineKind::PathAA,
        };
        Self { kind, variant }
    }
}

/// Which set of vertex/index buffers is currently bound for a
/// geometry draw call. `Dynamic` = per-frame tessellation buffers
/// (the historical default); `Boundary` = retained Phase 4 stable
/// slots produced by cache-miss snapshots. Tracked alongside
/// `current_pipeline` so the draw loop rebinds only when either axis
/// changes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BufferSource {
    Dynamic,
    Boundary,
}

/// Min/max indexed vertex in a batch's index range — used by the
/// Phase 4 snapshot path to check, in builds with debug assertions,
/// that a slice's batch draws only vertices the slice appended.
fn min_max_index(indices: &[u32]) -> Option<(u32, u32)> {
    let mut iter = indices.iter().copied();
    let first = iter.next()?;
    let mut min = first;
    let mut max = first;
    for v in iter {
        if v < min {
            min = v;
        }
        if v > max {
            max = v;
        }
    }
    Some((min, max))
}

/// Compute the union of all primitive bounds, ignoring primitives whose
/// bounds aren't computable (e.g. text without a measurer).
///
/// Text-BLIND — `Primitive::bounds()` is `None` for `Text`. No
/// production callers remain: the raster-snapshot path moved to
/// [`paint_bounds_of_primitives`] in audit E10 and the effect-group
/// scratch sizing paths in `tess_groups` followed in E11 (a scratch
/// sized without glyph extents crops them at the texture edge). Kept
/// test-only as the geometry-only baseline the E10 contract tests
/// compare the text-aware fold against.
#[cfg(test)]
fn bounds_of_primitives(primitives: &[Primitive]) -> Option<Rect> {
    let mut combined: Option<Rect> = None;
    for primitive in primitives {
        if let Some(bounds) = primitive.bounds() {
            combined = Some(match combined {
                Some(existing) => existing.union(&bounds),
                None => bounds,
            });
        }
    }
    combined
}

/// Text-aware paint-bounds fold for raster-snapshot sizing (audit
/// E10).
///
/// [`bounds_of_primitives`] skips `Text` (`Primitive::bounds()` is
/// `None`) while cached boundary segments DO embed the text's glyph
/// vertices — a promoted text+geometry boundary sized its raster
/// snapshot from geometry alone (glyphs cropped at the snapshot edge
/// exactly when the promotion optimization engaged) and a text-only
/// boundary folded to `None` (never promotable).
///
/// Text bounds come from the damage tracker's
/// [`crate::damage::text_damage_bounds`] — the same single
/// text-geometry authority the layer-tree `paint_bounds` fold uses
/// (audit D3, `composites::repaint_boundary::picture_primitive_bounds`)
/// — so snapshot sizing, layer damage, and flat damage agree on text
/// extents. Groups recurse with clip intersection + effect-padding
/// outset, mirroring that fold.
///
/// Policy difference from the D3 layer fold, on purpose: visible text
/// that cannot be measured (no measurer / degenerate measure) poisons
/// the WHOLE fold to `None`. The layer fold substitutes an
/// effectively-unbounded rect because damage normalization clamps it
/// to the viewport; here the result sizes a real texture and places
/// the composite quad, so "absent" (boundary keeps replaying cached
/// geometry, never promotes) is the only safe degradation.
fn paint_bounds_of_primitives(
    primitives: &[Primitive],
    text_measurer: Option<&crate::text::TextMeasurer>,
) -> Option<Rect> {
    let mut combined: Option<Rect> = None;
    for primitive in primitives {
        match paintable_bounds_of(primitive, text_measurer) {
            PaintableBounds::Bounds(bounds) => {
                combined = Some(match combined {
                    Some(existing) => existing.union(&bounds),
                    None => bounds,
                });
            }
            PaintableBounds::Empty => {}
            PaintableBounds::UnmeasurableText => return None,
        }
    }
    combined
}

/// Per-primitive result for [`paint_bounds_of_primitives`].
enum PaintableBounds {
    /// World-space bounds of paintable content.
    Bounds(Rect),
    /// Nothing paintable (empty/transparent text, no computable
    /// bounds, fully clipped group).
    Empty,
    /// Visible text that cannot be measured — sticky: the caller must
    /// abstain from producing bounds at all.
    UnmeasurableText,
}

fn paintable_bounds_of(
    primitive: &Primitive,
    text_measurer: Option<&crate::text::TextMeasurer>,
) -> PaintableBounds {
    match primitive {
        Primitive::Text(text) => {
            if text.is_empty() || text.style.color.is_transparent() {
                return PaintableBounds::Empty;
            }
            match crate::damage::text_damage_bounds(text, text_measurer) {
                Some(bounds) => PaintableBounds::Bounds(bounds),
                None => PaintableBounds::UnmeasurableText,
            }
        }
        Primitive::Group(group) => {
            let mut union: Option<Rect> = None;
            for child in &group.primitives {
                match paintable_bounds_of(child, text_measurer) {
                    PaintableBounds::Bounds(bounds) => {
                        union = Some(match union {
                            Some(existing) => existing.union(&bounds),
                            None => bounds,
                        });
                    }
                    PaintableBounds::Empty => {}
                    PaintableBounds::UnmeasurableText => {
                        return PaintableBounds::UnmeasurableText;
                    }
                }
            }
            let Some(mut bounds) = union else {
                return PaintableBounds::Empty;
            };
            if let Some(clip) = group.clip {
                let Some(clipped) = bounds.intersection(&clip) else {
                    return PaintableBounds::Empty;
                };
                bounds = clipped;
            }
            PaintableBounds::Bounds(match &group.effect {
                Some(effect) => bounds.outset(crate::layout::EdgeInsets::all(effect.padding())),
                None => bounds,
            })
        }
        other => match other.bounds() {
            Some(bounds) => PaintableBounds::Bounds(bounds),
            None => PaintableBounds::Empty,
        },
    }
}

#[inline]
fn pixel_x_to_ndc(x: f32, viewport_width: f32) -> f32 {
    if viewport_width <= 0.0 {
        return -1.0;
    }
    x / viewport_width * 2.0 - 1.0
}

#[inline]
fn pixel_y_to_ndc(y: f32, viewport_height: f32) -> f32 {
    if viewport_height <= 0.0 {
        return 1.0;
    }
    y / viewport_height * 2.0 - 1.0
}

// `DeviceExt::create_buffer_init_uniform` (the old per-frame
// uniform-buffer helper) was removed in Phase B.2.2. Per-frame uniforms
// live in the frame arena (`frame_arena_pool.rs`). Those of blur jobs,
// backdrop blurs, static graphics, shader effects and shader paint are
// staged on the uniform ring (`uniform_ring.rs`); the others (boundary
// overrides, raster composites and captures) each get a bind group of
// their own from `BufferPool::alloc_uniform_bind_group`.

/// Output resources for one blur job: the final blurred scratch texture
/// plus the uniform slot and texture bind group that the composite pass
/// uses to draw it back onto the main viewport.
struct BlurOutput {
    final_texture: ScratchTexture,
    uniform_slot: uniform_ring::UniformSlot,
    /// Memoized on the scratch texture (audit E9) — shared, not owned.
    texture_bind_group: std::sync::Arc<BindGroup>,
}

/// Cache key for resolved static vector artwork.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct StaticGraphicCacheKey {
    document_id: u64,
    logical_width_milli: u32,
    logical_height_milli: u32,
    target_width: u32,
    target_height: u32,
    display_scale_milli: u32,
    fit: GraphicFit,
    quality: GraphicQuality,
}

impl StaticGraphicCacheKey {
    fn new(
        graphic: &StaticGraphicPrimitive,
        target_width: u32,
        target_height: u32,
        scale_factor: f32,
    ) -> Self {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        Self {
            document_id: graphic.document.id(),
            logical_width_milli: (graphic.bounds.width() * 1_000.0).round().max(1.0) as u32,
            logical_height_milli: (graphic.bounds.height() * 1_000.0).round().max(1.0) as u32,
            target_width: target_width.max(1),
            target_height: target_height.max(1),
            display_scale_milli: (scale * 1_000.0).round().max(1.0) as u32,
            fit: graphic.fit,
            quality: graphic.quality,
        }
    }
}

struct StaticGraphicCacheEntry {
    texture_bind_group: Arc<BindGroup>,
    width: u32,
    height: u32,
}

/// Side data for a static vector graphic resolve captured during tessellation.
///
/// Phase C.2.1: the `depth` field carries the per-primitive depth slot
/// from `batch_sort` (v2 dispatch path). The legacy dispatch path passes
/// `0.0` — the static_graphic uniform writes this into `position.z`, so
/// `0.0` reproduces the historical behavior under the depth-stencil
/// pipeline. v2 dispatch overrides this with the value from
/// `batch.depths[0]` before the composite is bound.
#[derive(Debug, Clone)]
struct StaticGraphicJob {
    key: StaticGraphicCacheKey,
    graphic: StaticGraphicPrimitive,
    dest_rect: [f32; 4],
    texture_width: u32,
    texture_height: u32,
    transform: resvg::tiny_skia::Transform,
    depth: f32,
}

struct StaticGraphicOutput {
    uniform_slot: uniform_ring::UniformSlot,
    texture_bind_group: Arc<BindGroup>,
}

/// Side data for a backdrop-blur primitive captured during tessellation.
///
/// At the corresponding `DrawBatch::BackdropBlurComposite` boundary the
/// renderer copies the framebuffer behind `source_rect` into a scratch
/// texture, runs the separable Gaussian blur, and composites the result
/// back at `dest_rect` (same rect; we keep the names for symmetry with
/// `BlurJob`).
///
/// The fields are populated during tessellation and consumed by a future
/// in-pass composite path that needs access to the swapchain texture.
/// They are `dead_code` today; once that path lands, remove the allow.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(super) struct BackdropBlurJob {
    /// Effective Gaussian radius in physical pixels.
    pub(super) radius: f32,
    /// Source rect in viewport pixel coordinates.
    pub(super) source_rect: [f32; 4],
    /// Destination rect in viewport pixel coordinates (currently equal to
    /// `source_rect` — diverging would require warping).
    pub(super) dest_rect: [f32; 4],
    /// Corner radii (in physical pixels) for rounded clipping at composite.
    /// Currently unused (the composite pipeline draws a sharp quad); kept
    /// here so a future rounded-mask shader has access without a new field.
    pub(super) corner_radii_px: [f32; 4],
    /// Scratch texture size (in physical pixels) including blur padding.
    pub(super) scratch_width: u32,
    pub(super) scratch_height: u32,
}

/// Side data for a blurred subtree captured during tessellation.
///
/// The renderer fills the corresponding scratch texture before the main
/// pass runs, then composites it inline via [`DrawBatch::BlurComposite`].
#[derive(Debug, Clone)]
pub(super) struct BlurJob {
    /// Draw batches covering the inner primitives. Ranges point into the
    /// shared frame index buffer and preserve the nested primitives' pipeline
    /// order while rendering into the scratch texture.
    batches: Vec<DrawBatch>,
    /// Effective blur radius in physical pixels (after scale_factor and
    /// MAX_BLUR_RADIUS clamp).
    pub(super) radius: f32,
    /// Final destination rect in viewport pixel coordinates (where the
    /// composite quad will be drawn).
    pub(super) dest_rect: [f32; 4],
    /// Scratch texture size (in physical pixels) including blur padding.
    pub(super) scratch_width: u32,
    pub(super) scratch_height: u32,
    /// Translation applied to inner primitives so they tessellate
    /// relative to the scratch texture's origin (top-left at 0,0).
    /// Recorded for diagnostics and to make the data flow obvious; the
    /// translation itself is baked into the inner vertex positions.
    #[allow(dead_code)]
    pub(super) origin_offset: [f32; 2],
}

/// Unified GPU renderer using tessellation for all primitives.
///
/// This renderer fixes z-ordering issues by emitting draw batches in primitive
/// order, rather than batching by primitive type.
pub struct UnifiedRenderer {
    device: Arc<Device>,
    queue: Arc<Queue>,
    /// Single pipeline for all rendering. Translucent variant —
    /// alpha-blended fragments, no depth write. See
    /// [`pipeline_variant::PipelineVariant`]. Bound by the dispatch
    /// path for batches tagged `is_opaque = false` and `no_depth = false`.
    pipeline: RenderPipeline,
    /// Opaque variant of [`Self::pipeline`]: `Src` blend, depth-write
    /// enabled. Bound by the dispatch path for batches tagged
    /// `is_opaque = true` — batches whose primitives all classify
    /// opaque via [`Primitive::is_opaque`]. Allocated up-front so the
    /// dispatch path can pick a variant without paying pipeline-
    /// creation cost on the hot path.
    pipeline_opaque: RenderPipeline,
    /// Depth-noop variant of [`Self::pipeline`] (Phase C.1.2.5):
    /// alpha-blended fragments, no depth write, `Always` depth
    /// compare. Bound by the dispatch path for boundary-slice
    /// replays (both `DrawBatch::BoundaryGeometry` cache replays AND
    /// the snapshot path's just-tessellated `DrawBatch::Geometry`
    /// batches). Their vertices carry `depth = 0.0` placeholders
    /// from the legacy depth-unaware tessellator; binding this
    /// variant skips depth-buffer interaction entirely so the
    /// boundary content paints regardless of pre-slice depths and
    /// without perturbing the buffer for post-slice draws.
    pipeline_no_depth: RenderPipeline,
    /// Analytic SDF pipeline for rounded rectangles. Translucent variant.
    rounded_rect_pipeline: RenderPipeline,
    /// Opaque variant of [`Self::rounded_rect_pipeline`]. Bound by the
    /// dispatch path for opaque-tagged batches.
    rounded_rect_pipeline_opaque: RenderPipeline,
    /// Depth-noop variant of [`Self::rounded_rect_pipeline`] (Phase
    /// C.1.2.5). See [`Self::pipeline_no_depth`].
    rounded_rect_pipeline_no_depth: RenderPipeline,
    /// 1-D LUT line antialiasing pipeline. Translucent variant.
    line_aa_pipeline: RenderPipeline,
    /// Opaque variant of [`Self::line_aa_pipeline`]. Today
    /// `Primitive::is_opaque()` always returns false for Line / Text,
    /// so the opaque variant is constructible from the dispatch path
    /// for API symmetry but is never actually bound by the current
    /// classifier.
    #[allow(dead_code, reason = "Line/Text are never classified opaque")]
    line_aa_pipeline_opaque: RenderPipeline,
    /// Depth-noop variant of [`Self::line_aa_pipeline`] (Phase
    /// C.1.2.5). See [`Self::pipeline_no_depth`].
    line_aa_pipeline_no_depth: RenderPipeline,
    /// Derivative-based path antialiasing pipeline. Translucent variant.
    path_aa_pipeline: RenderPipeline,
    /// Opaque variant of [`Self::path_aa_pipeline`]. Path is never
    /// classified opaque today; constructible from the dispatch path
    /// for API symmetry but is never actually bound.
    #[allow(dead_code, reason = "Path is never classified opaque")]
    path_aa_pipeline_opaque: RenderPipeline,
    /// Depth-noop variant of [`Self::path_aa_pipeline`] (Phase
    /// C.1.2.5). See [`Self::pipeline_no_depth`].
    path_aa_pipeline_no_depth: RenderPipeline,
    /// Vertex buffer (triangles).
    vertex_buffer: Buffer,
    vertex_capacity: usize,
    vertex_buffer_pool: Vec<PooledBuffer>,
    /// Rounded-rect vertex buffer.
    rounded_rect_vertex_buffer: Buffer,
    rounded_rect_vertex_capacity: usize,
    rounded_rect_vertex_buffer_pool: Vec<PooledBuffer>,
    /// Line-AA vertex buffer.
    line_aa_vertex_buffer: Buffer,
    line_aa_vertex_capacity: usize,
    line_aa_vertex_buffer_pool: Vec<PooledBuffer>,
    /// Path-AA vertex buffer.
    path_aa_vertex_buffer: Buffer,
    path_aa_vertex_capacity: usize,
    path_aa_vertex_buffer_pool: Vec<PooledBuffer>,
    /// Index buffer.
    index_buffer: Buffer,
    index_capacity: usize,
    index_buffer_pool: Vec<PooledBuffer>,
    /// Unified texture atlas (white pixel + glyphs).
    atlas: UnifiedAtlas,
    /// Uniform buffer.
    uniform_buffer: Buffer,
    /// Uniform bind group.
    uniform_bind_group: BindGroup,
    #[allow(dead_code)]
    uniform_bind_group_layout: BindGroupLayout,
    /// Text system for font shaping.
    text_system: Arc<Mutex<TextSystem>>,
    /// CPU-side glyph rasterization cache (Tier 2).
    /// Stores rasterized glyphs to avoid re-rasterization on atlas eviction.
    raster_cache: GlyphRasterCache,
    /// The shared shaped-text cache (the `TextSystem`'s), looked up by
    /// atlas preparation and tessellation through `shaped_text_for`.
    shaped_text_cache: Arc<ShapedTextCache>,
    /// Reused vertex scratch buffer for tessellation.
    scratch_vertices: Vec<UnifiedVertex>,
    /// Reused rounded-rect vertex scratch buffer for tessellation.
    scratch_rounded_rect_vertices: Vec<RoundedRectVertex>,
    /// Reused line-AA vertex scratch buffer for tessellation.
    scratch_line_aa_vertices: Vec<LineAAVertex>,
    /// Reused path-AA vertex scratch buffer for tessellation.
    scratch_path_aa_vertices: Vec<PathAAVertex>,
    /// Reused index scratch buffer for tessellation.
    scratch_indices: Vec<u32>,
    /// Reused draw-batch scratch buffer for scissor-batched rendering.
    scratch_batches: Vec<DrawBatch>,
    /// Pending blur jobs collected during tessellation; consumed before
    /// the main render pass runs.
    scratch_blur_jobs: Vec<BlurJob>,
    /// Pending static vector graphic resolves collected during tessellation.
    scratch_static_graphic_jobs: Vec<StaticGraphicJob>,
    /// Pending backdrop-blur jobs collected during tessellation; consumed
    /// inline with the main render pass at the corresponding
    /// `DrawBatch::BackdropBlurComposite` boundary.
    scratch_backdrop_blur_jobs: Vec<BackdropBlurJob>,
    /// High-water mark of vertex usage observed in the current shrink window.
    scratch_vertex_highwater: usize,
    /// High-water mark of rounded-rect vertex usage observed in the current
    /// shrink window.
    scratch_rounded_rect_vertex_highwater: usize,
    /// High-water mark of line-AA vertex usage observed in the current
    /// shrink window.
    scratch_line_aa_vertex_highwater: usize,
    /// High-water mark of path-AA vertex usage observed in the current
    /// shrink window.
    scratch_path_aa_vertex_highwater: usize,
    /// High-water mark of index usage observed in the current shrink window.
    scratch_index_highwater: usize,
    /// High-water mark of batch usage observed in the current shrink window.
    scratch_batch_highwater: usize,
    /// Frames remaining in the current shrink-evaluation window.
    scratch_shrink_window_frames: u32,
    /// Pipeline + bind groups for the separable Gaussian blur shader.
    blur_pipeline: RenderPipeline,
    /// Pipeline + bind groups for the final composite quad. Declares a
    /// depth-stencil state to match the main pass's depth attachment.
    /// GreaterEqual (Translucent) variant — retained for callers that
    /// thread a real `batch_sort` depth into the quad; the blur
    /// dispatch paths bind [`Self::composite_pipeline_no_depth`].
    #[allow(
        dead_code,
        reason = "blur composites dispatch via the depth-noop variant (audit E3); \
                  the GreaterEqual variant is retained for API symmetry with the \
                  static-graphic pipeline trio and future depth-threaded callers"
    )]
    composite_pipeline: RenderPipeline,
    /// Depth-noop variant of [`Self::composite_pipeline`] (`Always`
    /// compare, no depth write). Bound for group-blur and
    /// backdrop-blur composite quads (audit E3): `vs_composite` writes
    /// `position.z = 0.0` — a placeholder, not a `batch_sort` depth
    /// slot — so the GreaterEqual variant rejected the quad wherever
    /// any opaque primitive wrote a positive depth this frame and
    /// frosted panels vanished over opaque content.
    composite_pipeline_no_depth: RenderPipeline,
    /// Pipeline for compositing resolved static vector artwork textures.
    /// Translucent variant.
    static_graphic_pipeline: RenderPipeline,
    /// Opaque variant of [`Self::static_graphic_pipeline`]. Static
    /// graphic primitives are never classified opaque (vector AA), so
    /// the variant is retained for API symmetry / future use.
    #[allow(dead_code, reason = "StaticGraphic is never classified opaque")]
    static_graphic_pipeline_opaque: RenderPipeline,
    /// Depth-noop variant of [`Self::static_graphic_pipeline`]
    /// (`Always` compare, no depth write). Bound for promoted-boundary
    /// raster composites (audit D5): the composite quad's uniforms
    /// carry a placeholder depth, so the GreaterEqual variant rejected
    /// the quad wherever any opaque primitive wrote a positive depth
    /// this frame — stable boundaries vanished exactly when the
    /// promotion optimization kicked in.
    static_graphic_pipeline_no_depth: RenderPipeline,
    /// Bind group layout for the source texture + sampler used by both
    /// blur and composite shaders.
    blur_texture_bind_group_layout: BindGroupLayout,
    /// Sampler used by blur + composite passes (linear, edge clamp).
    blur_sampler: wgpu::Sampler,
    /// Uniform bind group layout for resolved static graphic composites.
    static_graphic_uniform_bind_group_layout: BindGroupLayout,
    /// Texture bind group layout for resolved static graphic composites.
    static_graphic_texture_bind_group_layout: BindGroupLayout,
    /// Linear sampler for normal artwork scaling.
    static_graphic_linear_sampler: wgpu::Sampler,
    /// Nearest sampler for deliberately pixelated graphics.
    static_graphic_nearest_sampler: wgpu::Sampler,
    /// Uniform bind group layout for the line-AA pipeline.
    #[allow(
        dead_code,
        reason = "owns the layout the pipeline + scratch passes were built from; kept alive for safety"
    )]
    line_aa_uniform_bind_group_layout: BindGroupLayout,
    /// LUT (texture + sampler) bind group layout for the line-AA pipeline.
    #[allow(
        dead_code,
        reason = "owns the layout the pipeline + scratch passes were built from; kept alive for safety"
    )]
    line_aa_lut_bind_group_layout: BindGroupLayout,
    /// Per-frame uniform buffer for the line-AA pipeline (viewport + LUT range).
    line_aa_uniform_buffer: Buffer,
    /// Uniform bind group for the line-AA pipeline.
    line_aa_uniform_bind_group: BindGroup,
    /// LUT bind group (1-D R8 texture + linear sampler) for the line-AA pipeline.
    line_aa_lut_bind_group: BindGroup,
    /// Backing storage for the LUT texture — kept alive while the view is bound.
    #[allow(dead_code)]
    line_aa_lut_texture: wgpu::Texture,
    /// Linear sampler used by the line-AA shader to read the LUT.
    #[allow(dead_code)]
    line_aa_lut_sampler: wgpu::Sampler,
    /// Pool of offscreen textures for blur ping-pong.
    scratch_textures: ScratchTexturePool,
    /// Color target format for offscreen scratch passes (matches the
    /// surface format).
    scratch_format: TextureFormat,
    /// Reusable static vector artwork cache keyed by document and target.
    static_graphic_cache: LruCache<StaticGraphicCacheKey, StaticGraphicCacheEntry>,

    /// Pipelines for registered user shaders, indexed by `ShaderId::raw()`,
    /// cloned out of the device's pipeline set. Each declares a
    /// depth-stencil state matching the main pass (paint: `Translucent`,
    /// effect: `DepthNoop`).
    shader_pipelines: Vec<Option<RenderPipeline>>,
    /// The device's pipeline set every pipeline above came from.
    pipelines: Arc<pipelines::PipelineSet>,
    /// User-shader pipelines asked of the set and not built yet, with their
    /// index in `shader_pipelines`. Polled at the start of each frame.
    /// Construction waits for every registered shader, so only a pipeline
    /// asked for after construction (in tests, a staged one) waits here.
    pending_user_pipelines: Vec<(usize, pipelines::PipelineDesc)>,
    /// A primitive was skipped because what it draws with is not ready (a
    /// pending pipeline, or a glyph not rasterized yet). The compositor
    /// takes it and draws the next frame in full.
    skipped_primitive: bool,
    /// Asks this window for a Paint-lane frame. Installed by the render
    /// thread; `None` in a renderer that has no window.
    repaint: Option<pipelines::Repaint>,
    /// Side data for shader-paint primitives captured during tessellation.
    /// Consumed during the main render pass at each
    /// `DrawBatch::ShaderPaint` boundary.
    scratch_shader_paint_jobs: Vec<ShaderPaintJob>,
    /// Side data for shader-effect groups captured during tessellation.
    /// Pre-rendered into scratch textures before the main pass; the
    /// resulting bind groups are consumed at each
    /// `DrawBatch::ShaderEffectComposite` boundary in primitive order.
    scratch_shader_effect_jobs: Vec<ShaderEffectJob>,
    /// Per-`RepaintBoundary` retained tessellation (Phase 2 cache).
    ///
    /// Populated on cache-miss frames by snapshotting the boundary's
    /// vertex/index/batch contribution; consulted on cache-hit frames to
    /// short-circuit tessellation. Invalidated wholesale on viewport or
    /// scale change. Entries not touched for a frame are GC'd in
    /// [`Self::finalize_frame`].
    boundary_geometry_cache: BoundaryCacheMap,
    /// The segment lists of the entries dropped from
    /// `boundary_geometry_cache`, for the populations that follow: a
    /// boundary that is captured again does not allocate one.
    boundary_segment_lists: boundary_cache::SegmentListPool,
    /// Set from the moment a frame finds the boundary buffers exhausted
    /// until the next frame begins: that frame retains nothing more.
    /// The exhaustion returned every block to its allocator, those the
    /// frame's earlier batches replay from included, and a population
    /// would write its own geometry into them before those batches draw.
    boundary_populations_closed: bool,
    /// The copies that fill the blocks of the entries this frame
    /// populated, queued while it is tessellated and recorded into its
    /// encoder once its own buffers are written
    /// ([`Self::encode_population_copies`]). Empty between frames. Its
    /// capacity is kept.
    scratch_population_copies: Vec<boundary_buffers::PopulationCopy>,
    /// The blocks of entries that were dropped in the frame being
    /// tessellated after a slice of it had replayed them
    /// ([`Self::drop_boundary_entry_mid_frame`]). That frame's batches
    /// draw from them, so they go back to their allocators when the next
    /// frame begins.
    retired_boundary_blocks: Vec<boundary_buffers::BoundaryBlocks>,
    /// The count of uncaptured errors on this renderer's device, kept by
    /// the handler `install_gpu_error_handlers` put on it, or a count no
    /// handler moves for a device that keeps wgpu's own panicking handler.
    gpu_errors: crate::graphics::GpuErrorCount,
    /// What [`Self::gpu_errors`] read when this renderer's last frame
    /// began. A count that has moved when the next one begins says that a
    /// frame's encoder may not have run
    /// ([`Self::drop_boundary_entries_after_a_gpu_error`]).
    seen_gpu_errors: u64,
    /// Monotonic frame counter used for cache-entry GC. Bumped once per
    /// completed `render()` call.
    frame_counter: u64,
    /// Boundary-population budget (MR-07, V1-D18).
    population_gate: population_gate::PopulationGate,
    /// Render work this frame deferred, until the compositor takes it after
    /// the frame is rendered.
    render_deferrals: crate::render::RenderDeferrals,
    /// How many boundary populations this renderer has retained. The
    /// tests that say "replayed, not populated again" count them.
    #[cfg(test)]
    boundary_populations: u64,
    /// How many raster snapshots this renderer has captured. The tests
    /// that say "composited, not captured again" count them.
    #[cfg(test)]
    boundary_raster_captures: u64,
    /// How many times a cache hit measured what a boundary's body draws,
    /// for a raster snapshot of it
    /// ([`snapshot_bounds`](boundary_raster_cache::snapshot_bounds)). The
    /// tests that say "measured once" count them.
    #[cfg(test)]
    boundary_snapshot_measures: u64,
    /// How many `RasterCacheComposite` batches have reached the main passes
    /// ([`Self::raster_composites`]).
    #[cfg(any(test, feature = "test-introspection"))]
    raster_composites: u64,
    /// The work of the frame being rendered, counted where it is done and
    /// recorded once at the frame's end (`work_counts.rs`).
    frame_work: RenderWorkCounts,
    /// The work of every frame this renderer has rendered, summed
    /// ([`Self::render_work`]).
    #[cfg(any(test, feature = "test-introspection"))]
    work_total: RenderWorkCounts,
    /// Main-pass GPU timer (`gpu-timing`). Inert until a surface frame
    /// calls `begin_gpu_timing_frame`.
    #[cfg(feature = "gpu-timing")]
    gpu_pass_timer: super::gpu_pass_timer::GpuPassTimer,
    /// Mirror of the last byte payload written to each engine-managed
    /// GPU buffer; lets `render()` skip `Queue::write_buffer` calls
    /// when the new bytes are byte-equal to the previous frame's.
    upload_cache: upload_cache::UploadCache,
    /// Retained per-pipeline GPU vertex/index buffers holding cached
    /// boundary slices (Phase 4 stable-slot allocator). Cache hits
    /// draw directly against slots in these buffers without re-running
    /// CPU tessellation or uploading vertex data.
    boundary_buffers: boundary_buffers::BoundaryBufferSet,
    /// LRU-evicted store of boundary raster snapshots. Empty by
    /// default; populated by the snapshot capture pass when a boundary
    /// has been stable for `PROMOTION_THRESHOLD` consecutive cache-hit
    /// frames. See ADR-002.
    boundary_raster_cache: BoundaryRasterCache,
    /// Pending boundary raster capture jobs collected during
    /// tessellation; rendered into scratch textures at the top of
    /// `run_main_passes_with_backdrop_blur` (analogous to the existing
    /// blur / shader-effect job pipelines).
    scratch_boundary_raster_capture_jobs: Vec<boundary_raster_cache::RasterCaptureJob>,
    /// Output records for `DrawBatch::RasterCacheComposite` batches.
    /// Each entry holds the cloned bind group + UV math needed to
    /// composite a snapshot at the matching dest_rect. Cleared at the
    /// end of `run_main_passes_with_backdrop_blur`.
    scratch_boundary_raster_composite_jobs: Vec<boundary_raster_cache::RasterComposeJob>,
    /// Per-frame uniform overrides for `DrawBatch::BoundaryGeometry`
    /// batches emitted on behalf of animated boundaries whose cached
    /// vertex bytes encode a captured-frame world position
    /// (Wave 1 Phase 6 follow-up: eliminates the pre-promotion
    /// 1-3 px artifact), and for the `DrawBatch::Geometry` batches of
    /// such a boundary while it is drawn uncached. Indexed by the
    /// `uniform_override: Option<u32>` field on the batch. Linearly
    /// deduplicated by `origin_offset_px`
    /// so multiple boundaries sharing the same translate delta reuse
    /// one bind-group pair. Cleared at the start of each main pass.
    scratch_boundary_uniform_overrides: Vec<support::BoundaryUniformOverride>,
    /// Impeller-style 4-frame fence-free bump arena for per-frame
    /// GPU buffer allocations (uniform / vertex / index). Replaces
    /// per-frame `Device::create_buffer*` calls along the hot path.
    /// `begin_frame` is called at the top of every `render_source`.
    /// See [`frame_arena_pool::BufferPool`].
    frame_arena_pool: frame_arena_pool::BufferPool,
    /// Per-frame uniforms staged in [`Self::frame_arena_pool`]'s blocks,
    /// written once per frame and bound with dynamic offsets through bind
    /// groups made once per (arena, block, layout). See
    /// [`uniform_ring::UniformRing`].
    uniform_ring: uniform_ring::UniformRing,
    /// Cached `Depth32Float` depth attachment for the main render pass.
    /// Recreated when the target texture's size changes. `None` until
    /// the first `render_source` call sizes it.
    ///
    /// All shape pipelines declare a depth-stencil state at
    /// construction (Phase B.5), so every render pass that binds them
    /// must include a matching `depth_stencil_attachment`. The
    /// attachment is cleared to `0.0` (far plane) and uses
    /// `LoadOp::Clear` / `StoreOp::Store` semantics. Until B.5.4 wires
    /// the resolver and B.7 the dispatch, no primitive actually writes
    /// to this attachment — `GreaterEqual` against a cleared-to-zero
    /// buffer passes for every depth value.
    depth_texture: Option<wgpu::Texture>,
    /// View of [`Self::depth_texture`] for use in
    /// `RenderPassDepthStencilAttachment`. Held as `Arc` so the
    /// caller can clone the handle and hand it to a render-pass
    /// descriptor without holding a borrow on `&self` across helper
    /// invocations that need `&mut self`.
    depth_view: Option<Arc<wgpu::TextureView>>,
    /// Pixel dimensions of [`Self::depth_texture`]. Used to decide
    /// whether to recreate on size change.
    depth_texture_size: (u32, u32),
    /// Phase C.3.3: reusable scratch Vec for materializing
    /// non-`as_slice()` `PrimitiveSource` impls into the slice form
    /// that `render_source_v2` consumes. Today only
    /// `DisplayListReplay` (sparse damage-only replay) takes this
    /// route; the slice form is required because v2's occlusion +
    /// batch_sort pipeline indexes into the primitive Vec.
    scratch_materialized_source: Vec<Primitive>,
    /// Phase C.1.2.5: in-flight signal that the current
    /// `tessellate_primitive_and_push_batch` call is happening inside
    /// a boundary slice's snapshot path (or the v2 per-primitive
    /// fallback for an uncacheable / non-cache-hit slice). When set,
    /// the emitted `DrawBatch::Geometry` is tagged `no_depth = true`
    /// so the dispatcher routes it through the depth-noop pipeline
    /// variant — the boundary's vertices carry `depth = 0.0`
    /// placeholders and would otherwise be depth-rejected against
    /// any positive pre-slice depth under the `GreaterEqual` test.
    ///
    /// Set/cleared by `dispatch_boundary_slice_v2` and
    /// `try_handle_boundary_slice`'s tessellation loop around their
    /// `tessellate_one_primitive` calls. The flag also breaks
    /// coalesce with surrounding batches (`DrawBatch::push` keys on
    /// `no_depth`) so the slice's content stays in a separately
    /// dispatchable batch instead of merging into a pre-slice batch
    /// that carries the wrong depth-test variant.
    pub(crate) tessellating_boundary_slice_no_depth: bool,
    /// In-flight companion of `tessellating_boundary_slice_no_depth`: the
    /// uniform override (an index into
    /// `scratch_boundary_uniform_overrides`) that
    /// `tessellate_primitive_and_push_batch` tags its
    /// `DrawBatch::Geometry` with.
    ///
    /// Set while `try_handle_boundary_slice` tessellates a cache-hit slice
    /// with a translate-only `replay_delta`: on the frame that populates
    /// it, and on every frame its population is deferred (V1-D18). The
    /// bytes that loop produces sit at the captured-frame position, and
    /// the override's `origin_offset` draws them at the current one, as it
    /// does for a replay. `None` otherwise.
    tessellating_boundary_slice_uniform_override: Option<u32>,
}

/// Per-frame work emitted by tessellation for one `Primitive::Shader`.
///
/// Holds what the renderer needs at the matching
/// [`DrawBatch::ShaderPaint`](super::unified::DrawBatch::ShaderPaint) boundary:
/// the uniform slots of the engine and user uniforms, staged on the
/// uniform ring when the primitive was tessellated.
///
/// Phase C.2.2: the `depth` field plus the cached `dest_rect_ndc` /
/// `uv_rect` let the v2 dispatch path patch `batch_sort`'s depth into
/// the staged engine uniform after `tessellate_one_primitive` returns.
/// The patch rewrites the slot's staged bytes before the frame's flush,
/// so the GPU sees only the patched depth and the job keeps its one
/// engine slot. The legacy dispatch path leaves `depth` at `0.0`
/// (matching the pre-C.2.2 behaviour where the WGSL hard-coded `0.0` into
/// `position.z`).
#[derive(Debug)]
pub(super) struct ShaderPaintJob {
    pub(super) shader_id: ShaderId,
    /// `ShaderEngineUniforms`, bound at `@group(0)`.
    engine_slot: uniform_ring::UniformSlot,
    /// The shader's own uniforms, bound at `@group(1)`.
    user_slot: uniform_ring::UniformSlot,
    /// NDC-space top-left (xy) and bottom-right (zw) of the composite
    /// quad — needed to rewrite the engine uniform under v2 dispatch
    /// once `depth` has been patched.
    pub(super) dest_rect_ndc: [f32; 4],
    /// UV-space top-left (xy) and bottom-right (zw) of the composite
    /// quad — always `[0, 0, 1, 1]` for paint-flavor; stored for the
    /// same v2-patch reason as `dest_rect_ndc`.
    pub(super) uv_rect: [f32; 4],
    /// Per-primitive depth slot from `batch_sort`'s monotonic depth
    /// assignment. The legacy dispatch path leaves this at 0.0; the
    /// v2 dispatch path overrides it from `batch.depths[0]` after
    /// `tessellate_one_primitive` returns and patches it into the
    /// staged engine uniform.
    pub(super) depth: f32,
}

/// Side data for an effect-flavor shader group captured during tessellation.
///
/// The renderer renders `batches` (the inner subtree) into a scratch
/// texture before the main pass runs, then composites that scratch
/// through the user fragment shader at the matching
/// [`DrawBatch::ShaderEffectComposite`] boundary.
#[derive(Debug, Clone)]
pub(super) struct ShaderEffectJob {
    /// Draw batches covering the inner subtree, tessellated relative to
    /// the scratch texture's top-left.
    batches: Vec<DrawBatch>,
    /// Shader id to dispatch at the composite boundary.
    shader_id: ShaderId,
    /// User uniforms for the shader, used to build the user bind group
    /// during effect-job rendering.
    uniforms: crate::render::ShaderUniforms,
    /// Final destination rect in physical pixels.
    dest_rect: [f32; 4],
    /// Scratch texture size in physical pixels.
    scratch_width: u32,
    scratch_height: u32,
}

/// Output resources for one shader-effect job: the scratch texture
/// holding the rendered subtree plus the uniform slots and texture bind
/// group the composite pass uses to draw it through the user fragment
/// shader.
struct ShaderEffectOutput {
    final_texture: ScratchTexture,
    shader_id: ShaderId,
    engine_slot: uniform_ring::UniformSlot,
    user_slot: uniform_ring::UniformSlot,
    /// Memoized on the scratch texture (audit E9) — shared, not owned.
    texture_bind_group: std::sync::Arc<BindGroup>,
}

impl UnifiedRenderer {
    /// Begin the render stage of the frame about to be rendered (V1-D18;
    /// ADR-047 rule R1): `budget` is its render-stage budget r(T), which
    /// bounds boundary population in that frame, and `started` the instant
    /// the stage began, from which the budget runs (PF-15). `None` starts
    /// the budget at the renderer's own frame start. The start bounds the
    /// next rendered frame only; the budget stays until it is replaced.
    pub(crate) fn begin_render_stage(
        &mut self,
        budget: std::time::Duration,
        started: Option<std::time::Instant>,
    ) {
        self.population_gate.begin_stage(budget, started);
    }

    /// Bound boundary population by `budget` from here on, with no render
    /// stage start: each frame's budget runs from its own start.
    #[cfg(test)]
    pub(crate) fn set_population_budget(&mut self, budget: std::time::Duration) {
        self.population_gate.set_budget(budget);
    }

    /// What is left of the render-stage budget r(T) of the frame being
    /// rendered: r(T) less the time since its render stage began,
    /// zero once it is spent, and r(T) itself outside a frame (before any
    /// stage was begun, the population gate's default budget,
    /// `DEFAULT_RENDER_BUDGET`). One clock read inside a frame, and none
    /// outside one, where nothing is spent. The glyph worker's raster cap
    /// will read it.
    ///
    /// Public so that it is not dead code before the glyph worker calls it.
    pub fn render_stage_remaining(&self) -> std::time::Duration {
        let gate = &self.population_gate;
        gate.stage().remaining(|| gate.now())
    }

    /// Defer render work that would draw `region` (logical window
    /// coordinates) and is estimated at `estimate`. Work that fits a
    /// later frame re-arms one: the region stays in the window's damage and
    /// the render thread signals `WakeReason::DEFERRED`. Work whose estimate
    /// alone exceeds this frame's render-stage budget r(T) never fits, and
    /// is only counted on the window's wake slot. Fitting work whose region
    /// has no area, or an extent that is not finite, re-arms nothing: the
    /// window's damage cannot hold such a region.
    ///
    /// Nothing in kui calls it yet: the population gate's deferrals need no
    /// re-arm, since a populated cache only speeds later frames. It is
    /// public so that it is not dead code before a renderer calls it.
    pub fn defer_render_work(
        &mut self,
        region: crate::layout::Rect,
        estimate: std::time::Duration,
    ) {
        let never_fits = self.population_gate.stage().never_fits(estimate);
        self.render_deferrals.defer(region, never_fits);
    }

    /// The render work this frame deferred, once.
    pub(crate) fn take_render_deferrals(&mut self) -> crate::render::RenderDeferrals {
        std::mem::take(&mut self.render_deferrals)
    }

    /// Load a font from bytes.
    pub fn load_font(&mut self, data: &[u8]) -> usize {
        let mut text_system = crate::text::lock_text_system(&self.text_system);
        text_system.load_font(data)
    }

    /// Load a font from a file.
    pub fn load_font_file(&mut self, path: &std::path::Path) -> std::io::Result<usize> {
        let mut text_system = crate::text::lock_text_system(&self.text_system);
        text_system.load_font_file(path)
    }

    /// Clear the glyph cache.
    pub fn clear_cache(&mut self) {
        self.atlas.clear();
    }

    /// How many batches the main passes have composited from a boundary's
    /// raster snapshot since this renderer was made: one per
    /// `RasterCacheComposite` batch of every frame that reached its main
    /// passes, whether or not the frame's damage scissors leave it a pixel
    /// to draw. A test reads it before and after a frame to tell a frame
    /// composited from a snapshot from one that replayed geometry.
    #[cfg(any(test, feature = "test-introspection"))]
    pub const fn raster_composites(&self) -> u64 {
        self.raster_composites
    }

    /// Get atlas statistics.
    pub fn atlas_stats(&self) -> (usize, f32, u32, u32) {
        let dims = self.atlas.dimensions();
        (
            self.atlas.glyph_count(),
            self.atlas.utilization(),
            dims.0,
            dims.1,
        )
    }

    /// Get a TextMeasurer that shares the underlying TextSystem.
    ///
    /// This can be stored in the Environment for use during layout.
    pub fn text_measurer(&self) -> crate::text::TextMeasurer {
        crate::text::TextMeasurer::from_shared(self.text_system.clone())
    }

    /// Lazily create / recreate the cached depth attachment to match
    /// `(width, height)` physical pixels. Returns a cloned `Arc` over
    /// the view for use in `RenderPassDepthStencilAttachment::view`.
    ///
    /// Phase B.5: every shape pipeline declares a `Depth32Float`
    /// depth-stencil state, so every render pass that binds one must
    /// include a matching depth attachment. This helper centralises
    /// allocation so the size-tracking logic lives in one place and
    /// the depth texture's lifetime tracks the renderer's lifetime
    /// (no per-frame `Device::create_texture` cost in steady state).
    pub(crate) fn ensure_depth_view(&mut self, width: u32, height: u32) -> Arc<wgpu::TextureView> {
        let want = (width.max(1), height.max(1));
        if self.depth_view.is_none() || self.depth_texture_size != want {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("kui_depth_attachment"),
                size: wgpu::Extent3d {
                    width: want.0,
                    height: want.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.depth_texture = Some(texture);
            self.depth_view = Some(Arc::new(view));
            self.depth_texture_size = want;
        }
        Arc::clone(
            self.depth_view
                .as_ref()
                .expect("depth_view was just initialised"),
        )
    }

    /// Allocate a transient depth attachment of `(width, height)` sized
    /// for an offscreen scratch pass. Unlike [`Self::ensure_depth_view`]
    /// this does not cache — every call allocates a fresh texture.
    ///
    /// Used for the offscreen blur / shader-effect / boundary-raster
    /// passes, which bind shape pipelines (and so require a depth
    /// attachment) but are themselves rare and short-lived. The
    /// returned texture should be dropped after the pass it backs
    /// completes. Caching would add code without a meaningful payoff
    /// — these passes don't run every frame.
    #[allow(
        dead_code,
        reason = "wired by render_passes / jobs after pipeline refactor"
    )]
    pub(crate) fn alloc_offscreen_depth_attachment(
        &self,
        width: u32,
        height: u32,
        label: &'static str,
    ) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    }
}

#[inline]
fn blur_group_origin_translation(dest_left: f32, dest_top: f32) -> Transform2D {
    Transform2D::from_translation(crate::layout::Point::new(-dest_left, -dest_top))
}

/// Pad the destination rect by `padding_px` (the blur radius rounded
/// up to whole pixels) and snap the resulting source rect to integer
/// pixel boundaries — floor on the top-left, ceil on the bottom-right
/// — so the GPU copy origin matches the composite UV math exactly.
///
/// Why this snap matters: [`super::super::primitives::BackdropBlurPrimitive`]
/// bounds can sit at fractional pixel positions (any HiDPI scale that
/// turns a logical layout offset into a non-integer physical pixel, or
/// any widget at a sub-pixel logical position). The `copy_texture_to_texture`
/// origin downstream uses `source_rect[0].round()`, but the composite
/// UV is computed against the raw `source_rect[0]`. Without snapping,
/// the blurred output is shifted by `fract(source_rect[0])` relative
/// to where the unblurred backdrop sits — a sub-pixel registration
/// error visible as a faint outline at the rect edges where blurred
/// and unblurred content meet.
///
/// Snapping the source rect upstream eliminates the inconsistency:
/// all downstream consumers see integer-aligned values, so the copy
/// origin and the UV offset refer to the same swapchain pixel.
fn snap_backdrop_blur_source_rect(
    dest_rect: [f32; 4],
    padding_px: f32,
    viewport: Size,
) -> [f32; 4] {
    let viewport_w = viewport.width.max(0.0);
    let viewport_h = viewport.height.max(0.0);
    let src_left = (dest_rect[0] - padding_px).max(0.0).floor();
    let src_top = (dest_rect[1] - padding_px).max(0.0).floor();
    let src_right = (dest_rect[2] + padding_px).min(viewport_w).ceil();
    let src_bottom = (dest_rect[3] + padding_px).min(viewport_h).ceil();
    [src_left, src_top, src_right, src_bottom]
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct StaticGraphicResolvePlan {
    target_width: u32,
    target_height: u32,
    transform: resvg::tiny_skia::Transform,
}

fn static_graphic_resolve_plan(
    graphic: &StaticGraphicPrimitive,
    scale_factor: f32,
) -> Option<StaticGraphicResolvePlan> {
    if !graphic.is_visible() {
        return None;
    }
    let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    // Use world bounds so the rasterized texture target sizes account for
    // any non-identity transform scale (C1 Phase 5 — see ADR-003).
    let plan =
        graphic
            .document
            .render_plan(graphic.world_bounds().size, scale_factor, graphic.quality);
    let target_width = plan.physical_width;
    let target_height = plan.physical_height;
    let transform = static_graphic_resvg_transform(
        graphic.document.size(),
        Size::new(target_width as f32, target_height as f32),
        graphic.fit,
        scale_factor,
    );

    Some(StaticGraphicResolvePlan {
        target_width,
        target_height,
        transform,
    })
}

fn static_graphic_resvg_transform(
    document_size: Size,
    target_physical_size: Size,
    fit: GraphicFit,
    scale_factor: f32,
) -> resvg::tiny_skia::Transform {
    match fit {
        GraphicFit::Contain | GraphicFit::Cover => {
            let width_scale = target_physical_size.width / document_size.width;
            let height_scale = target_physical_size.height / document_size.height;
            let scale = if matches!(fit, GraphicFit::Cover) {
                width_scale.max(height_scale)
            } else {
                width_scale.min(height_scale)
            };
            let drawn_size = Size::new(document_size.width * scale, document_size.height * scale);
            let tx = (target_physical_size.width - drawn_size.width) * 0.5;
            let ty = (target_physical_size.height - drawn_size.height) * 0.5;
            resvg::tiny_skia::Transform::from_translate(tx, ty).pre_scale(scale, scale)
        }
        GraphicFit::Fill => resvg::tiny_skia::Transform::from_scale(
            target_physical_size.width / document_size.width,
            target_physical_size.height / document_size.height,
        ),
        GraphicFit::None => resvg::tiny_skia::Transform::from_scale(scale_factor, scale_factor),
    }
}

fn logical_bounds_to_physical(bounds: Rect, scale_factor: f32) -> [f32; 4] {
    [
        bounds.left() * scale_factor,
        bounds.top() * scale_factor,
        bounds.right() * scale_factor,
        bounds.bottom() * scale_factor,
    ]
}

#[inline]
fn vector_supersample_dest_bounds(
    content_bounds: Rect,
    policy: crate::render::VectorSupersamplingPolicy,
) -> Rect {
    content_bounds.outset(EdgeInsets::all(
        GroupEffect::VectorSupersample(policy).padding(),
    ))
}

#[inline]
fn premultiplied_alpha_blend() -> wgpu::BlendState {
    wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
}

/// `Depth32Float` depth attachment format used by every render pass
/// that binds a shape pipeline (Phase B.5).
pub(super) const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Build the `DepthStencilState` for a given pipeline variant.
///
/// All shape pipelines share the same depth attachment format
/// ([`DEPTH_FORMAT`]); the per-variant axes are (1) whether the
/// pipeline writes to the depth buffer and (2) which compare function
/// the pipeline uses. See [`PipelineVariant`] for the rationale on
/// each.
///
/// Opaque + translucent variants use `GreaterEqual`: "higher depth
/// wins". The depth buffer is cleared to `0.0` at the start of the
/// pass (= far plane); primitives' depths are in `[0, 1)` and increase
/// with submission order, so the test passes as long as no earlier
/// opaque fragment at the same `(x, y)` has written a strictly larger
/// depth. The depth-noop variant uses `Always` to paint regardless of
/// the depth buffer's contents — needed for boundary-slice replays
/// whose cached/snapshot vertices carry the legacy `depth = 0.0`
/// placeholder (see Phase C.1.2.5).
pub(super) fn depth_state_for_variant(
    variant: pipeline_variant::PipelineVariant,
) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(variant.depth_write_enabled()),
        depth_compare: Some(variant.depth_compare()),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

fn clamp_image_source_rect(source: Rect, document_size: Size) -> Rect {
    let left = source.left().clamp(0.0, document_size.width.max(0.0));
    let top = source.top().clamp(0.0, document_size.height.max(0.0));
    let right = source.right().clamp(left, document_size.width.max(left));
    let bottom = source.bottom().clamp(top, document_size.height.max(top));
    Rect::from_xywh(left, top, right - left, bottom - top)
}

#[cfg(test)]
mod tests;
