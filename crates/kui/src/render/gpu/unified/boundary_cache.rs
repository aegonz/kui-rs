//! Per-`RepaintBoundary` retained tessellation cache (Phase 4 stable-slot version).
//!
//! Phase 2 introduced this cache as a CPU-side store of tessellated
//! vertex/index data per `RepaintBoundary`. Phase 4 promotes that
//! store to GPU-resident buffers: each cached segment now records a
//! slot handle into the boundary vertex/index buffers, and replay
//! emits a [`DrawBatch::BoundaryGeometry`](super::support::DrawBatch::BoundaryGeometry)
//! that the draw loop fulfils by binding the boundary buffers and
//! issuing a `draw_indexed` against the retained slot — no CPU
//! tessellation, no `extend_from_slice`, no upload.
//!
//! An entry belongs to one capture of its boundary: it records the
//! [`BoundaryCaptureId`] of the slice that populated it and is replayed
//! only for slices of that capture. Any other slice finds it stale, however
//! the frames in between were lost (PF-1).
//!
//! An entry also belongs to the ancestor clip it was populated under. A
//! slice recorded under a clip holds only the primitives that reach into
//! the clip, so the entry made from it holds no more than that, and it is
//! replayed only under a clip that one covers (PF-17).
//!
//! The cache covers pure geometry (`Rect` / `Circle` / `Line` /
//! `Path` / `Shadow`) plus atlas-backed primitives (`Text` / `Image`).
//! Atlas-backed coverage works because the cache's [`CacheVersion`]
//! tracks the unified atlas's mutation generation: any `clear` /
//! `defragment` / `rebuild` / successful `try_grow` bumps that counter
//! and wholesale-invalidates the cache. Slices containing shader
//! paints, static graphics, backdrop blurs, or groups are not cached
//! because their tessellation has external side effects
//! (scratch-texture jobs, shader-pipeline state) that the replay path
//! would skip — leaving the scratch outputs un-emitted and the
//! on-screen result wrong. See [`primitive_is_cacheable`].

use std::collections::HashMap;

use crate::interaction::ElementId;
use crate::layout::{Rect, Size};
use crate::render::{BoundaryCaptureId, Primitive};

use super::slot_allocator::SlotRange;
use super::support::{GeometryPipeline, ScissorRect};

/// Cache key information that must match between snapshot and replay.
///
/// Any change to viewport size, scale factor, or atlas generation
/// invalidates the entire cache:
/// - viewport / scale: cached vertices were tessellated in physical
///   pixel space; rescaling would produce the wrong on-screen size.
/// - atlas generation: a `clear` / `defragment` / `rebuild` /
///   successful `try_grow` on the unified atlas reassigns UV
///   coordinates for already-cached sprites, so any cached vertices
///   that embed atlas UVs (text, image, *and* the pure-geometry white
///   UV used by solid fills) point at the wrong texels after the
///   atlas mutates. Pure-geometry slices also gate on this because
///   `white_uv` itself shifts when the atlas grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct CacheVersion {
    pub(super) viewport_w_bits: u32,
    pub(super) viewport_h_bits: u32,
    pub(super) scale_factor_bits: u32,
    pub(super) atlas_generation: u64,
}

impl CacheVersion {
    pub(super) fn new(viewport: Size, scale_factor: f32, atlas_generation: u64) -> Self {
        Self {
            viewport_w_bits: viewport.width.to_bits(),
            viewport_h_bits: viewport.height.to_bits(),
            scale_factor_bits: scale_factor.to_bits(),
            atlas_generation,
        }
    }
}

/// One cached draw batch represented as GPU-resident geometry.
///
/// All vertex and index data lives in the per-pipeline boundary
/// vertex / index buffers; the segment stores only slot handles plus
/// the metadata needed to issue a `draw_indexed` call against those
/// retained bytes.
#[derive(Debug, Clone, Copy)]
pub(super) struct CachedSegment {
    pub(super) pipeline: GeometryPipeline,
    pub(super) scissor: Option<ScissorRect>,
    /// Opacity of the cached primitive (B.5.1 classification). Cached
    /// alongside the slot metadata so cache-hit replay can emit a
    /// [`super::support::DrawBatch::BoundaryGeometry`] that selects
    /// the correct pipeline variant (B.5.3) without re-running the
    /// classifier against a primitive list that may no longer be
    /// available to the replay path.
    pub(super) is_opaque: bool,
    /// Byte range in the pipeline's boundary vertex buffer holding
    /// this segment's vertices. `vertex_slot.start` is guaranteed to
    /// be a multiple of the pipeline's vertex stride.
    pub(super) vertex_slot: SlotRange,
    /// Byte range in the boundary index buffer holding this segment's
    /// indices. Indices are stored zero-based relative to the
    /// segment's vertex slot (re-mapped at snapshot time), so the
    /// draw call uses `base_vertex = vertex_slot.start / stride` to
    /// reach the slot.
    pub(super) index_slot: SlotRange,
    /// Number of indices this segment draws (`index_slot.len() / 4`).
    pub(super) index_count: u32,
    /// Base-vertex offset (in vertices) for the `draw_indexed` call.
    /// Equals `vertex_slot.start / pipeline_vertex_stride`.
    pub(super) base_vertex: i32,
}

/// Per-boundary retained tessellation produced on the most recent
/// cache-miss frame for that boundary. A future cache-hit frame
/// emits draw calls referencing each segment's GPU slot directly.
#[derive(Debug)]
pub(super) struct BoundaryGeometryCache {
    pub(super) version: CacheVersion,
    /// The capture whose primitives `segments` were tessellated from (the
    /// [`BoundarySlice::capture_id`](crate::render::BoundarySlice) of the
    /// slice that populated the entry). The entry answers a cache-hit slice
    /// only while the slice names the same capture: a `cache_hit` flag
    /// compares a slice with the frame its producer emitted before it, and
    /// the renderer does not render every frame a producer emits (PF-1).
    pub(super) capture_id: BoundaryCaptureId,
    /// The ancestor clip of the slice that populated the entry, in the
    /// tessellators' physical-pixel `[left, top, right, bottom]` encoding
    /// ([`NO_CLIP`](super::super::types::UnifiedVertex::NO_CLIP) when
    /// there was none).
    ///
    /// `segments` hold what that slice held, and a slice recorded under a
    /// clip does not hold its whole capture: `RenderContext::add` drops
    /// each primitive that lies outside the open clip. The population also
    /// stored the clip as every segment's scissor. So the entry answers a
    /// cache-hit slice only under a clip this one covers
    /// ([`clip_covers`](super::boundary_slice::clip_covers)). The capture
    /// id cannot tell: a capture stays valid, with the same id, while the
    /// clip around it narrows and widens again (PF-17).
    pub(super) populated_clip: [f32; 4],
    pub(super) segments: Vec<CachedSegment>,
    pub(super) last_used_frame: u64,
    /// Consecutive cache-hit frames this boundary has accumulated.
    /// Saturates at `Layer::raster_cache_state::PROMOTION_THRESHOLD`.
    /// Reset to 0 on any cache miss / snapshot repopulation. See
    /// ADR-002.
    pub(super) consecutive_cache_hits: u8,
    /// `true` iff the renderer's `boundary_raster_cache` holds a
    /// snapshot texture for this boundary. The composite-side
    /// dispatch emits `DrawBatch::RasterCacheComposite` (one quad)
    /// instead of N `BoundaryGeometry` draws when this is set.
    /// Cleared on demotion (cache miss / version mismatch / a hit that
    /// shows another body of the capture / LRU eviction).
    pub(super) raster_promoted: bool,
    /// Where the boundary's body is now, in logical pixels: the paint
    /// bounds of the last slice the entry answered, moved by that slice's
    /// `replay_delta`. A promoted boundary's snapshot is composited over
    /// this rect. `None` while the body has no bounds that can be
    /// measured. The population sets it to where the body's primitives
    /// sit, and every hit sets it before anything reads it.
    pub(super) paint_bounds: Option<Rect>,
    /// The same bounds where the body's primitives sit, which is where
    /// the boundary was captured and where `segments` are: `paint_bounds`
    /// without the `replay_delta`.
    ///
    /// They tell a body that has moved from another body. A `replay_delta`
    /// moves `paint_bounds` and leaves these alone. A slice recorded under
    /// another clip holds other primitives of the same capture
    /// (`RenderContext::add` keeps the ones that reach into the clip), and
    /// these bounds change with them, also when the new body happens to be
    /// as large as the one before.
    ///
    /// A raster snapshot is a picture of `segments` over the rect these
    /// bounds were at the hit that made it, and the composite stretches
    /// that picture over `paint_bounds`. So a promoted boundary is
    /// composited only while these are that rect: a hit with other bounds
    /// drops the snapshot.
    pub(super) captured_paint_bounds: Option<Rect>,
}

impl BoundaryGeometryCache {
    #[cfg(test)]
    pub(super) fn new(version: CacheVersion, frame_counter: u64) -> Self {
        Self {
            version,
            capture_id: BoundaryCaptureId::next(),
            populated_clip: super::super::types::UnifiedVertex::NO_CLIP,
            segments: Vec::new(),
            last_used_frame: frame_counter,
            consecutive_cache_hits: 0,
            raster_promoted: false,
            paint_bounds: None,
            captured_paint_bounds: None,
        }
    }
}

/// Cache table keyed by [`ElementId`] (the `RepaintBoundary` owner id).
pub(super) type BoundaryCacheMap = HashMap<ElementId, BoundaryGeometryCache>;

/// Pre-tessellation snapshot of the live `batches` and `indices` Vec
/// lengths. Taken just before a boundary slice is tessellated; the
/// post-tessellation `batches[pre.batch_len..]` range identifies which
/// batches the slice produced for GPU-slot promotion, and each batch's
/// `start_index..end_index` gives the vertex range the snapshot reads.
///
/// `index_len` is the slice's first index. A slice whose first primitives
/// coalesced into the batch before it extended that batch past
/// `index_len` instead of pushing one of its own; the snapshot path
/// splits the batch there, so that the slice's whole geometry lies in
/// `batches[pre.batch_len..]` (PF-9).
///
/// `vertex_bytes` is what the four per-pipeline vertex buffers held, in
/// bytes. With `index_len` it measures what the slice appended, which is
/// what a population of it uploads (PF-12).
#[derive(Debug, Clone, Copy)]
pub(super) struct SnapshotState {
    pub(super) batch_len: usize,
    pub(super) index_len: usize,
    pub(super) vertex_bytes: usize,
}

/// Decide whether a primitive's tessellation is safe to retain across
/// frames as GPU-resident vertex/index data.
///
/// Returns `true` for primitives whose tessellation is a function of
/// the primitive value alone given the [`CacheVersion`] gate (viewport,
/// scale, atlas generation):
///
/// - Pure geometry — `Rect`, `Circle`, `Line`, `Path`, `Shadow`.
/// - Atlas-backed primitives — `Text` and `Image`. These embed atlas
///   UVs in their cached vertices; the atlas-generation lane of
///   `CacheVersion` invalidates the cache whenever the atlas
///   reassigns those UVs (clear / defragment / rebuild / grow). New
///   glyphs inserted into fresh texels don't bump the atlas
///   generation, so caches that pre-date the insertion stay valid.
///
/// `Group`, `StaticGraphic`, `BackdropBlur`, and `Shader` remain
/// uncacheable: they emit side-effect jobs (scratch textures, shader
/// pipeline state) that the cache replay path would skip — leaving
/// the scratch outputs un-emitted and the on-screen result wrong.
pub(super) const fn primitive_is_cacheable(primitive: &Primitive) -> bool {
    matches!(
        primitive,
        Primitive::Rect(_)
            | Primitive::Circle(_)
            | Primitive::Line(_)
            | Primitive::Path(_)
            | Primitive::Shadow(_)
            | Primitive::Text(_)
            | Primitive::Image(_)
    )
}

/// Decide whether the entire slice range `[start, end)` is cacheable.
/// Returns `false` if any primitive in the range is non-cacheable;
/// this matches the MVP "all-or-nothing" caching policy described in
/// the module docs.
pub(super) fn slice_is_cacheable(primitives: &[Primitive], start: usize, end: usize) -> bool {
    primitives[start..end].iter().all(primitive_is_cacheable)
}

#[cfg(test)]
mod tests {
    use crate::layout::{Rect, Size};
    use crate::style::Color;

    use super::*;

    #[test]
    fn cache_version_round_trips_viewport_and_scale() {
        let v = CacheVersion::new(Size::new(1280.0, 720.0), 2.0, 7);
        assert_eq!(v.viewport_w_bits, 1280.0_f32.to_bits());
        assert_eq!(v.viewport_h_bits, 720.0_f32.to_bits());
        assert_eq!(v.scale_factor_bits, 2.0_f32.to_bits());
        assert_eq!(v.atlas_generation, 7);
    }

    #[test]
    fn cache_version_distinguishes_changed_viewport_or_scale() {
        let base = CacheVersion::new(Size::new(800.0, 600.0), 1.0, 0);
        let resized = CacheVersion::new(Size::new(900.0, 600.0), 1.0, 0);
        let rescaled = CacheVersion::new(Size::new(800.0, 600.0), 2.0, 0);
        let regen = CacheVersion::new(Size::new(800.0, 600.0), 1.0, 1);
        assert_ne!(base, resized);
        assert_ne!(base, rescaled);
        assert_ne!(
            base, regen,
            "atlas-generation lane must participate in cache version equality"
        );
    }

    #[test]
    fn primitive_is_cacheable_includes_pure_geometry_and_atlas_backed() {
        let rect = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        let circle = Primitive::filled_circle(crate::layout::Point::new(0.0, 0.0), 5.0, Color::RED);
        let line = Primitive::line(
            crate::layout::Point::new(0.0, 0.0),
            crate::layout::Point::new(10.0, 0.0),
            crate::style::Stroke::new(Color::RED, 1.0),
        );
        let text = Primitive::text(
            "hi",
            crate::layout::Point::new(0.0, 0.0),
            crate::style::TextStyle::default(),
        );
        assert!(primitive_is_cacheable(&rect));
        assert!(primitive_is_cacheable(&circle));
        assert!(primitive_is_cacheable(&line));
        assert!(
            primitive_is_cacheable(&text),
            "Phase 2.1: text is cacheable under atlas-generation gating"
        );

        // Group stays uncacheable: replay would skip the recursive
        // tessellation (and any scratch jobs the subtree emits).
        let group = Primitive::Group(crate::render::primitives::GroupPrimitive::with_primitives(
            vec![],
        ));
        assert!(!primitive_is_cacheable(&group));
    }

    #[test]
    fn slice_is_cacheable_rejects_uncacheable_groups() {
        let pure = vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::BLUE),
        ];
        assert!(slice_is_cacheable(&pure, 0, 2));

        let with_text = vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
            Primitive::text(
                "phase 2.1 allowed",
                crate::layout::Point::new(0.0, 0.0),
                crate::style::TextStyle::default(),
            ),
        ];
        assert!(
            slice_is_cacheable(&with_text, 0, 2),
            "Phase 2.1: text-containing slice is cacheable"
        );

        let with_group = vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
            Primitive::Group(crate::render::primitives::GroupPrimitive::with_primitives(
                vec![],
            )),
        ];
        assert!(
            !slice_is_cacheable(&with_group, 0, 2),
            "groups remain uncacheable"
        );
        // The leading pure-geometry sub-slice is still cacheable.
        assert!(slice_is_cacheable(&with_group, 0, 1));
    }

    #[test]
    fn boundary_geometry_cache_tracks_last_used_frame() {
        let v = CacheVersion::new(Size::new(100.0, 100.0), 1.0, 0);
        let mut cache = BoundaryGeometryCache::new(v, 42);
        assert_eq!(cache.last_used_frame, 42);
        assert!(cache.segments.is_empty());
        cache.last_used_frame = 100;
        assert_eq!(cache.last_used_frame, 100);
    }

    #[test]
    fn cached_segment_carries_slot_metadata() {
        // Smoke test the Phase 4 layout: every required slot field is
        // exposed and Copy-able for cheap snapshots into draw lists.
        let segment = CachedSegment {
            pipeline: GeometryPipeline::Unified,
            scissor: None,
            is_opaque: false,
            vertex_slot: SlotRange::new(0, 64),
            index_slot: SlotRange::new(0, 24),
            index_count: 6,
            base_vertex: 0,
        };
        let copy = segment;
        assert_eq!(copy.pipeline, segment.pipeline);
        assert_eq!(copy.is_opaque, segment.is_opaque);
        assert_eq!(copy.vertex_slot, segment.vertex_slot);
        assert_eq!(copy.index_slot, segment.index_slot);
        assert_eq!(copy.index_count, segment.index_count);
        assert_eq!(copy.base_vertex, segment.base_vertex);
    }
}
