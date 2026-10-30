//! Per-`RepaintBoundary` retained tessellation cache (Phase 4 stable-slot version).
//!
//! Phase 2 introduced this cache as a CPU-side store of tessellated
//! vertex/index data per `RepaintBoundary`. Phase 4 promotes that
//! store to GPU-resident buffers: each entry owns the blocks of the
//! boundary vertex/index buffers its geometry lies in, each cached
//! segment records where in them it draws from, and replay emits a
//! [`DrawBatch::BoundaryGeometry`](super::support::DrawBatch::BoundaryGeometry)
//! that the draw loop fulfils by binding the boundary buffers and
//! issuing a `draw_indexed` against the retained bytes — no CPU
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

use rustc_hash::FxHashMap;

use crate::interaction::ElementId;
use crate::layout::{Rect, Size};
use crate::render::{BoundaryCaptureId, Primitive};

use super::boundary_buffers::BoundaryBlocks;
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
/// All vertex and index data lives in the blocks of the segment's entry
/// ([`BoundaryGeometryCache::blocks`]); the segment stores only what a
/// `draw_indexed` call against those retained bytes takes.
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
    /// The segment's first index in the boundary index buffer: where the
    /// entry's index block begins, plus where the segment's indices began
    /// among those of its slice.
    pub(super) first_index: u32,
    /// Number of indices this segment draws.
    pub(super) index_count: u32,
    /// Base-vertex offset (in vertices) for the `draw_indexed` call: what
    /// takes the segment's indices, which are those of the frame that
    /// populated the entry, to its vertices in the pipeline's block. The
    /// same for every segment of a pipeline, and negative when the block
    /// begins before the slice's vertices did in that frame
    /// ([`BoundaryBlocks::base_vertex`]).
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
    /// The slots in the boundary buffers that hold the geometry `segments`
    /// draw: at most four vertex blocks and one index block. The entry
    /// owns them, and whatever drops it returns them.
    pub(super) blocks: BoundaryBlocks,
    /// Set from the population until the frame's encoder holds the copies
    /// that fill `blocks`
    /// ([`PopulationCopy`](super::boundary_buffers::PopulationCopy)): the
    /// blocks hold nothing yet. Nothing draws from them meanwhile. A
    /// second slice of the boundary in the frame that populated it is
    /// drawn from the frame's own buffers, as the first was, and it
    /// neither counts as a hit nor queues a raster capture. Whatever
    /// drops the entry meanwhile drops its copies, and may return its
    /// blocks at once.
    pub(super) copies_pending: bool,
    pub(super) segments: Vec<CachedSegment>,
    /// The frame that last used the entry: the one that populated it, or
    /// the last whose slice replayed it or was culled over it. An entry
    /// dropped in the frame it was replayed in keeps its blocks until
    /// that frame is submitted
    /// ([`UnifiedRenderer::drop_boundary_entry_mid_frame`](super::UnifiedRenderer::drop_boundary_entry_mid_frame)).
    pub(super) last_used_frame: u64,
    /// Consecutive cache-hit frames this boundary has accumulated.
    /// Saturates at `Layer::raster_cache_state::PROMOTION_THRESHOLD`.
    /// Reset to 0 on any cache miss / snapshot repopulation. See
    /// ADR-002.
    pub(super) consecutive_cache_hits: u8,
    /// `true` once a raster snapshot of this boundary was captured. The
    /// composite-side dispatch emits `DrawBatch::RasterCacheComposite`
    /// (one quad) instead of N `BoundaryGeometry` draws when this is set
    /// and the renderer's `boundary_raster_cache` holds the snapshot.
    /// Cleared on demotion (cache miss / version mismatch / a hit that
    /// shows another body of the capture). The raster cache's eviction of
    /// the snapshot leaves it set: the boundary replays its retained
    /// geometry from then on, and no new snapshot of it is captured.
    pub(super) raster_promoted: bool,
    /// Set by the hit that reached the promotion threshold when a raster
    /// snapshot of the body would be longer on a side than a scratch
    /// texture can be
    /// ([`snapshot_fits`](super::boundary_raster_cache::snapshot_fits)).
    /// The boundary is not promoted, and the hits after it replay its
    /// retained geometry without measuring the body again: that walks
    /// every command of every stroked path in it
    /// ([`snapshot_bounds`](super::boundary_raster_cache::snapshot_bounds)).
    /// Cleared, with `consecutive_cache_hits`, by a hit that shows another
    /// body. Nothing else changes the answer while the entry lives: the
    /// scale is part of `version`, and a renderer's scratch textures keep
    /// their limit.
    pub(super) too_large_for_a_snapshot: bool,
    /// Where the boundary's body is now, in logical pixels: the paint
    /// bounds of the last slice the entry answered, moved by that slice's
    /// `replay_delta`. A promoted boundary's snapshot is composited as far
    /// from where it was captured as this rect stands from
    /// `captured_paint_bounds`, in a frame where that is a whole number of
    /// physical pixels
    /// ([`composite_origin`](super::boundary_raster_cache::composite_origin)).
    /// `None` while the body has no bounds that can be measured. The
    /// population sets it to where the body's primitives sit, and every
    /// hit sets it before anything reads it.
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
    /// A raster snapshot is a picture of `segments` over every whole
    /// physical pixel they colour, which the hit that made it measured
    /// from these bounds
    /// ([`snapshot_bounds`](super::boundary_raster_cache::snapshot_bounds)),
    /// and the composite moves that picture as far as `paint_bounds` stand
    /// from these. So a promoted boundary is composited only while these
    /// are the bounds they were at that hit: a hit with other bounds drops
    /// the snapshot.
    pub(super) captured_paint_bounds: Option<Rect>,
}

impl BoundaryGeometryCache {
    #[cfg(test)]
    pub(super) fn new(version: CacheVersion, frame_counter: u64) -> Self {
        Self {
            version,
            capture_id: BoundaryCaptureId::next(),
            populated_clip: super::super::types::UnifiedVertex::NO_CLIP,
            blocks: BoundaryBlocks::EMPTY,
            copies_pending: false,
            segments: Vec::new(),
            last_used_frame: frame_counter,
            consecutive_cache_hits: 0,
            raster_promoted: false,
            too_large_for_a_snapshot: false,
            paint_bounds: None,
            captured_paint_bounds: None,
        }
    }
}

/// Cache table keyed by [`ElementId`] (the `RepaintBoundary` owner id).
/// Looked up per boundary on every frame; FxHash because ids are internal
/// (no HashDoS exposure) and a fixed hasher keeps churn growth seed-free.
pub(super) type BoundaryCacheMap = FxHashMap<ElementId, BoundaryGeometryCache>;

/// The segment lists of entries that were dropped, kept for the
/// populations that follow.
///
/// A boundary that is captured again loses its entry and is populated
/// again, usually with as many segments as before. The list of the entry
/// that went serves the population that follows, so a re-capture does not
/// allocate one. Every way an entry is dropped gives its list here. A
/// population that no kept list holds grows one or allocates: the first
/// ones of a renderer, those of more boundaries at once than the lists
/// kept, and one of more segments than any list kept has room for.
#[derive(Debug)]
pub(super) struct SegmentListPool {
    /// Empty lists with their capacity, [`Self::KEPT`] at most.
    lists: Vec<Vec<CachedSegment>>,
}

impl SegmentListPool {
    /// How many lists are kept. One more than that replaces the smallest
    /// when it is larger, and is freed otherwise.
    pub(super) const KEPT: usize = 8;

    pub(super) fn new() -> Self {
        Self {
            lists: Vec::with_capacity(Self::KEPT),
        }
    }

    /// An empty list for a population of `segments` segments: the smallest
    /// kept one that holds them, so that a large list is left for a large
    /// population. With none that large, the largest is grown; with none
    /// at all, a new one is allocated. A population of no segments takes
    /// none.
    pub(super) fn take(&mut self, segments: usize) -> Vec<CachedSegment> {
        if segments == 0 {
            return Vec::new();
        }
        let capacities = || self.lists.iter().map(Vec::capacity).enumerate();
        let fitting = capacities()
            .filter(|&(_, capacity)| capacity >= segments)
            .min_by_key(|&(_, capacity)| capacity);
        let Some((index, _)) =
            fitting.or_else(|| capacities().max_by_key(|&(_, capacity)| capacity))
        else {
            return Vec::with_capacity(segments);
        };
        let mut list = self.lists.swap_remove(index);
        list.reserve(segments);
        list
    }

    /// Keep the list of an entry that was dropped.
    pub(super) fn give(&mut self, mut list: Vec<CachedSegment>) {
        list.clear();
        if list.capacity() == 0 {
            return;
        }
        if self.lists.len() < Self::KEPT {
            self.lists.push(list);
            return;
        }
        if let Some(smallest) = self.lists.iter_mut().min_by_key(|kept| kept.capacity())
            && smallest.capacity() < list.capacity()
        {
            *smallest = list;
        }
    }

    /// The capacities of the lists kept.
    #[cfg(test)]
    pub(super) fn capacities(&self) -> Vec<usize> {
        self.lists.iter().map(Vec::capacity).collect()
    }
}

/// Pre-tessellation snapshot of the live `batches` and `indices` Vec
/// lengths. Taken just before a boundary slice is tessellated; the
/// post-tessellation `batches[pre.batch_len..]` range identifies which
/// batches the slice produced for GPU-slot promotion, and each batch's
/// `start_index..end_index` gives the run of the slice's indices that its
/// segment draws. The vertices the slice appended are the tail of each
/// pipeline's Vec past `vertex_counts`.
///
/// `index_len` is the slice's first index. A slice whose first primitives
/// coalesced into the batch before it extended that batch past
/// `index_len` instead of pushing one of its own; the snapshot path
/// splits the batch there, so that the slice's whole geometry lies in
/// `batches[pre.batch_len..]` (PF-9).
///
/// `vertex_counts` are the vertices each per-pipeline vertex buffer held,
/// at the pipeline's [`GeometryPipeline::slot`]. With `index_len` they say
/// what the slice appended, which is what a population of it retains: the
/// tail of each buffer from there on (PF-12). The slice's indices count
/// from them, so they are also what takes a retained index to its vertex
/// ([`BoundaryBlocks::base_vertex`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct SnapshotState {
    pub(super) batch_len: usize,
    pub(super) index_len: usize,
    pub(super) vertex_counts: [usize; GeometryPipeline::ALL.len()],
}

impl SnapshotState {
    /// What each per-pipeline vertex buffer held, in bytes, at the
    /// pipeline's [`GeometryPipeline::slot`]: where the slice's vertices
    /// begin in it.
    pub(super) fn vertex_byte_offsets(&self) -> [usize; GeometryPipeline::ALL.len()] {
        GeometryPipeline::ALL
            .map(|pipeline| self.vertex_counts[pipeline.slot()] * pipeline.vertex_stride())
    }

    /// What the four per-pipeline vertex buffers held, in bytes.
    pub(super) fn vertex_bytes(&self) -> usize {
        self.vertex_byte_offsets().iter().sum()
    }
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

    /// The table is looked up per boundary on every frame and churns with
    /// the boundaries a view swap replaces, so it must hash an id the same
    /// way in every renderer instead of seeding a hasher per instance.
    #[test]
    fn boundary_cache_maps_hash_an_id_the_same_way() {
        use std::hash::BuildHasher;

        // A fixed-key SipHash would pass the check below too; the table must
        // also keep the fast hasher.
        let _: &rustc_hash::FxBuildHasher = BoundaryCacheMap::default().hasher();
        let id = ElementId::from_raw(1 << 40);
        let hashes: Vec<u64> = (0..16)
            .map(|_| BoundaryCacheMap::default().hasher().hash_one(id))
            .collect();
        assert!(
            hashes.iter().all(|hash| *hash == hashes[0]),
            "cache maps hashed the same id differently: {hashes:?}",
        );
    }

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
    fn cached_segment_carries_draw_metadata() {
        // Smoke test the Phase 4 layout: every field a draw takes is
        // exposed and Copy-able for cheap snapshots into draw lists.
        let segment = CachedSegment {
            pipeline: GeometryPipeline::Unified,
            scissor: None,
            is_opaque: false,
            first_index: 12,
            index_count: 6,
            base_vertex: -4,
        };
        let copy = segment;
        assert_eq!(copy.pipeline, segment.pipeline);
        assert_eq!(copy.is_opaque, segment.is_opaque);
        assert_eq!(copy.first_index, segment.first_index);
        assert_eq!(copy.index_count, segment.index_count);
        assert_eq!(copy.base_vertex, segment.base_vertex);
    }

    #[test]
    fn a_snapshot_state_counts_its_vertex_bytes_by_pipeline() {
        let state = SnapshotState {
            batch_len: 0,
            index_len: 0,
            vertex_counts: [1, 2, 3, 4],
        };
        assert_eq!(state.vertex_bytes(), 36 + 2 * 100 + 3 * 44 + 4 * 32);
    }

    /// A list with room for `capacity` segments and one segment in it.
    fn used_list(capacity: usize) -> Vec<CachedSegment> {
        let mut list = Vec::with_capacity(capacity);
        list.push(CachedSegment {
            pipeline: GeometryPipeline::Unified,
            scissor: None,
            is_opaque: true,
            first_index: 0,
            index_count: 6,
            base_vertex: 0,
        });
        list
    }

    #[test]
    fn a_dropped_entry_s_segment_list_serves_the_next_population() {
        let mut pool = SegmentListPool::new();
        let list = used_list(207);
        let capacity = list.capacity();
        pool.give(list);

        let before = crate::alloc_counter::thread_snapshot();
        let taken = pool.take(207);
        let allocated = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(taken.is_empty(), "the list is handed out empty");
        assert_eq!(taken.capacity(), capacity);
        assert!(allocated.is_zero(), "taking it allocated: {allocated:?}");
        assert!(pool.capacities().is_empty(), "a list is handed out once");
    }

    #[test]
    fn a_population_takes_the_smallest_list_that_holds_it() {
        let mut pool = SegmentListPool::new();
        for capacity in [3_168, 4, 207] {
            pool.give(used_list(capacity));
        }
        // The small population leaves the large lists for large ones.
        assert!((4..207).contains(&pool.take(2).capacity()));
        assert!((207..3_168).contains(&pool.take(100).capacity()));
        assert!(pool.take(3_000).capacity() >= 3_168);
        assert!(pool.capacities().is_empty());
    }

    #[test]
    fn a_population_larger_than_every_kept_list_grows_the_largest() {
        let mut pool = SegmentListPool::new();
        for capacity in [4, 64] {
            pool.give(used_list(capacity));
        }
        assert!(pool.take(500).capacity() >= 500);
        assert_eq!(pool.capacities().len(), 1, "the small list stays");
        assert!(pool.capacities()[0] < 64);
        assert!(pool.take(1).capacity() >= 4);
        // With no list kept, a new one is allocated.
        assert!(pool.capacities().is_empty());
        assert!(pool.take(9).capacity() >= 9);
    }

    #[test]
    fn a_population_of_no_segments_takes_no_list() {
        let mut pool = SegmentListPool::new();
        pool.give(used_list(16));
        assert_eq!(pool.take(0).capacity(), 0);
        assert_eq!(pool.capacities().len(), 1);
        // And a list that never held anything is not kept.
        pool.give(Vec::new());
        assert_eq!(pool.capacities().len(), 1);
    }

    #[test]
    fn the_pool_keeps_a_bounded_number_of_lists_and_prefers_the_large_ones() {
        let mut pool = SegmentListPool::new();
        for capacity in 1..=SegmentListPool::KEPT {
            pool.give(used_list(capacity * 10));
        }
        assert_eq!(pool.capacities().len(), SegmentListPool::KEPT);
        let smallest = |pool: &SegmentListPool| pool.capacities().into_iter().min().unwrap();
        let kept_smallest = smallest(&pool);

        // A list smaller than every kept one is freed.
        pool.give(used_list(1));
        assert_eq!(pool.capacities().len(), SegmentListPool::KEPT);
        assert_eq!(smallest(&pool), kept_smallest);

        // A larger one takes the place of the smallest.
        pool.give(used_list(3_168));
        assert_eq!(pool.capacities().len(), SegmentListPool::KEPT);
        assert!(smallest(&pool) > kept_smallest);
        assert!(pool.capacities().into_iter().max().unwrap() >= 3_168);
    }
}
