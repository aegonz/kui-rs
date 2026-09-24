//! Spatial indexing for efficient hit-testing.
//!
//! This module provides an R-tree-based spatial index for O(log n) point queries
//! during mouse event routing. Without this, hit-testing is O(n) where n is the
//! number of interactive elements.
//!
//! # Architecture
//!
//! ```text
//! MouseMoved { x, y }
//!        │
//!        ▼
//! SpatialIndex::query_point(x, y)
//!        │
//!        ▼
//! Returns topmost element at that point
//! ```
//!
//! # Usage
//!
//! The container seeds the spatial index on first layout and refreshes it
//! lazily before indexed positional routing when later layout makes it stale:
//!
//! ```ignore
//! // Before an indexed positional query when geometry is stale
//! spatial_index.rebuild(entries);
//!
//! // On mouse event
//! if let Some(entry) = spatial_index.query_point(point) {
//!     // Route event to entry.id
//! }
//! ```

use std::sync::Arc;

use rstar::{AABB, PointDistance, RTree, RTreeObject};
use std::ops::ControlFlow;

use crate::interaction::ElementId;
use crate::layout::{Point, Rect};
use crate::metrics::metrics;

/// Per-entry hit-test capabilities.
///
/// An element can be any combination of click target, scroll target,
/// and opaque scroll occluder. Stored on each [`SpatialEntry`] so one
/// spatial index can serve both the click query (filter `CLICK`) and
/// the scroll query (filter `SCROLL | OPAQUE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HitCaps(u8);

impl HitCaps {
    pub const NONE: Self = Self(0);
    /// Receives positional input (clicks, drags, hover, gesture-arena).
    pub const CLICK: Self = Self(1 << 0);
    /// Receives scroll input (wheel + trackpad pan/zoom).
    pub const SCROLL: Self = Self(1 << 1);
    /// Occludes scroll for elements spatially behind it (overlays).
    pub const OPAQUE: Self = Self(1 << 2);

    /// True if `self` shares any bit with `other`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
    /// True if `self` contains all bits of `other`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
    /// True if no capabilities are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// Set the bits in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl std::ops::BitOr for HitCaps {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// An entry in the spatial index representing an interactive element.
///
/// `path` is an [`Arc<[usize]>`] rather than a `Vec<usize>` so the
/// per-layout walk can build each element's path once and share it by
/// refcount across the unified (capability-tagged) spatial index and the
/// `id_to_path` map — instead of cloning the same path twice per
/// element. `Arc<[usize]>` derefs to `[usize]`, so existing `&[usize]`
/// accessors keep working.
///
/// `PartialEq` is derived so `rebuild_spatial_index` can compare a
/// freshly-collected entry set against the set currently backing the
/// R-trees and skip the `bulk_load` when they are byte-identical
/// (`Arc` compares by value, not pointer, so a rebuilt-but-identical
/// path still counts as equal).
#[derive(Debug, Clone, PartialEq)]
pub struct SpatialEntry {
    /// The unique ID of this element.
    pub id: ElementId,
    /// The element's bounding rectangle in window coordinates.
    pub bounds: Rect,
    /// Path from root to this element (indices into children arrays).
    pub path: Arc<[usize]>,
    /// Z-order for determining which element is on top at a point.
    /// Higher values are drawn on top of lower values.
    pub z_order: u32,
    /// Hit-test capabilities for this entry (click / scroll / opaque).
    /// Lets a single index serve both the click and scroll queries.
    pub caps: HitCaps,
}

impl SpatialEntry {
    /// Create a new spatial entry with no hit-test capabilities set.
    pub fn new(id: ElementId, bounds: Rect, path: Arc<[usize]>, z_order: u32) -> Self {
        Self {
            id,
            bounds,
            path,
            z_order,
            caps: HitCaps::NONE,
        }
    }

    /// Create a new spatial entry with explicit hit-test capabilities.
    pub fn with_caps(
        id: ElementId,
        bounds: Rect,
        path: Arc<[usize]>,
        z_order: u32,
        caps: HitCaps,
    ) -> Self {
        Self {
            id,
            bounds,
            path,
            z_order,
            caps,
        }
    }
}

impl RTreeObject for SpatialEntry {
    type Envelope = AABB<[f32; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(
            [self.bounds.left(), self.bounds.top()],
            [self.bounds.right(), self.bounds.bottom()],
        )
    }
}

impl PointDistance for SpatialEntry {
    fn distance_2(&self, point: &[f32; 2]) -> f32 {
        // Distance squared from point to rectangle
        let dx = if point[0] < self.bounds.left() {
            self.bounds.left() - point[0]
        } else if point[0] > self.bounds.right() {
            point[0] - self.bounds.right()
        } else {
            0.0
        };

        let dy = if point[1] < self.bounds.top() {
            self.bounds.top() - point[1]
        } else if point[1] > self.bounds.bottom() {
            point[1] - self.bounds.bottom()
        } else {
            0.0
        };

        dx * dx + dy * dy
    }

    fn contains_point(&self, point: &[f32; 2]) -> bool {
        self.bounds.contains(Point::new(point[0], point[1]))
    }
}

/// R-tree spatial index for efficient point queries.
///
/// This provides O(log n) hit-testing instead of O(n) tree traversal.
pub struct SpatialIndex {
    tree: RTree<SpatialEntry>,
    /// Generation counter, incremented on each rebuild.
    /// Can be used to invalidate caches.
    generation: u64,
}

impl Default for SpatialIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl SpatialIndex {
    /// Create a new empty spatial index.
    pub fn new() -> Self {
        Self {
            tree: RTree::new(),
            generation: 0,
        }
    }

    /// Rebuild the index from a slice of new entries.
    ///
    /// Uses bulk loading for efficient tree construction. The caller invokes
    /// this only for a laid-out initial frame or when lazily materializing a
    /// stale spatial frame. The slice is cloned into an
    /// owned `Vec` for `RTree::bulk_load` (which requires ownership);
    /// the caller retains the slice's backing buffer as a comparison
    /// mirror so it can decide, *before* calling this, whether the
    /// entries changed at all (see
    /// `ViewContainer::rebuild_spatial_index`). Cloning here only costs
    /// on frames that genuinely rebuild — the heavy work is building
    /// the tree, which dwarfs one `Vec` clone.
    ///
    /// Skips the rebuild entirely when the new entries are empty AND
    /// the current tree is already empty — rstar's `bulk_load(vec![])`
    /// still allocates a fresh root node (`ParentNode::new_root` does
    /// `Vec::with_capacity(MAX_SIZE+1)` inside rstar), so eliding the
    /// call when nothing has changed saves one alloc per layout for
    /// indices that stay empty (e.g. the passive-hover index for any
    /// tree without `participates_in_passive_hover_hit_testing`
    /// elements).
    pub fn rebuild(&mut self, entries: &[SpatialEntry]) {
        metrics().record_spatial_rebuild(entries.len() as u64);
        if entries.is_empty() && self.tree.size() == 0 {
            return;
        }
        self.tree = RTree::bulk_load(entries.to_vec());
        self.generation = self.generation.wrapping_add(1);
    }

    /// Query for the topmost element at a point.
    ///
    /// Returns the entry with the highest z_order that contains the point,
    /// or None if no element contains the point.
    pub fn query_point(&self, point: Point) -> Option<&SpatialEntry> {
        let coords = [point.x, point.y];
        let mut best = None;
        let _: ControlFlow<()> = self.tree.locate_all_at_point_int(&coords, |entry| {
            if best.is_none_or(|current: &SpatialEntry| current.z_order < entry.z_order) {
                best = Some(entry);
            }
            ControlFlow::Continue(())
        });
        best
    }

    /// Highest-z entry containing `point` whose caps intersect `mask`.
    /// Mirror of [`Self::query_point`] but filtered by capability, so the
    /// click query (`HitCaps::CLICK`) and the scroll query
    /// (`HitCaps::SCROLL | HitCaps::OPAQUE`) can share one index.
    pub fn query_point_with_caps(&self, point: Point, mask: HitCaps) -> Option<&SpatialEntry> {
        let coords = [point.x, point.y];
        let mut best = None;
        let _: ControlFlow<()> = self.tree.locate_all_at_point_int(&coords, |entry| {
            if entry.caps.intersects(mask)
                && best.is_none_or(|current: &SpatialEntry| current.z_order < entry.z_order)
            {
                best = Some(entry);
            }
            ControlFlow::Continue(())
        });
        best
    }

    /// Visit every entry containing `point` without constructing rstar's
    /// heap-spilling selection iterator. The recursive internal visitor is the
    /// allocation-free primitive for translated-scroll verification loops.
    pub(crate) fn visit_all_at_point(&self, point: Point, mut visitor: impl FnMut(&SpatialEntry)) {
        let coords = [point.x, point.y];
        let _: ControlFlow<()> = self.tree.locate_all_at_point_int(&coords, |entry| {
            visitor(entry);
            ControlFlow::Continue(())
        });
    }

    /// Query for all elements at a point.
    ///
    /// Returns an iterator over all entries containing the point,
    /// useful for implementing event bubbling or finding overlapping elements.
    pub fn query_all_at_point(&self, point: Point) -> impl Iterator<Item = &SpatialEntry> {
        let coords = [point.x, point.y];
        self.tree.locate_all_at_point(&coords)
    }

    /// Query for elements within a rectangle.
    ///
    /// Returns an iterator over all entries that intersect the rectangle.
    pub fn query_rect(&self, rect: Rect) -> impl Iterator<Item = &SpatialEntry> {
        let envelope = AABB::from_corners([rect.left(), rect.top()], [rect.right(), rect.bottom()]);
        self.tree.locate_in_envelope_intersecting(&envelope)
    }

    /// Get the current generation counter.
    ///
    /// This is incremented each time the index is rebuilt, useful for
    /// cache invalidation.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Check if the index is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tree.size() == 0
    }

    /// Get the number of entries in the index.
    #[inline]
    pub fn len(&self) -> usize {
        self.tree.size()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(
        _id: u64,
        left: f32,
        top: f32,
        width: f32,
        height: f32,
        z_index: u32,
    ) -> SpatialEntry {
        SpatialEntry::new(
            ElementId::new(),
            Rect::from_xywh(left, top, width, height),
            Arc::from([] as [usize; 0]),
            z_index,
        )
    }

    #[test]
    fn test_empty_index() {
        let index = SpatialIndex::new();
        assert!(index.is_empty());
        assert_eq!(index.len(), 0);
        assert!(index.query_point(Point::new(0.0, 0.0)).is_none());
    }

    #[test]
    fn test_single_entry() {
        let mut index = SpatialIndex::new();
        let entry = make_entry(1, 0.0, 0.0, 100.0, 100.0, 0);
        let id = entry.id;

        index.rebuild(&[entry]);

        assert!(!index.is_empty());
        assert_eq!(index.len(), 1);

        // Point inside
        let hit = index.query_point(Point::new(50.0, 50.0));
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().id, id);

        // Point outside
        let miss = index.query_point(Point::new(150.0, 50.0));
        assert!(miss.is_none());
    }

    #[test]
    fn test_z_order() {
        let mut index = SpatialIndex::new();

        // Two overlapping entries with different z-order
        let back = make_entry(1, 0.0, 0.0, 100.0, 100.0, 0);
        let front = make_entry(2, 25.0, 25.0, 50.0, 50.0, 1);
        let front_id = front.id;

        index.rebuild(&[back, front]);

        // Point in overlap should return higher z-order
        let hit = index.query_point(Point::new(50.0, 50.0));
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().id, front_id);
    }

    #[test]
    fn test_generation_increments_only_when_tree_changes() {
        let mut index = SpatialIndex::new();
        assert_eq!(index.generation(), 0);

        // Empty → empty: no change, no increment (rebuild is elided
        // to avoid rstar's per-call root-node allocation).
        index.rebuild(&[]);
        assert_eq!(index.generation(), 0);
        index.rebuild(&[]);
        assert_eq!(index.generation(), 0);

        // Empty → non-empty: real change, increment.
        let entry = make_entry(1, 0.0, 0.0, 10.0, 10.0, 0);
        index.rebuild(std::slice::from_ref(&entry));
        assert_eq!(index.generation(), 1);

        // Non-empty → non-empty (same entry payload): treated as a
        // change because the tree was rebuilt (we don't compare
        // entry contents — only the empty-elision is the no-op).
        index.rebuild(&[entry]);
        assert_eq!(index.generation(), 2);

        // Non-empty → empty: real change, increment.
        index.rebuild(&[]);
        assert_eq!(index.generation(), 3);

        // Back to empty → empty: no increment again.
        index.rebuild(&[]);
        assert_eq!(index.generation(), 3);
    }

    #[test]
    fn test_query_all_at_point() {
        let mut index = SpatialIndex::new();

        // Two overlapping entries
        let entry1 = make_entry(1, 0.0, 0.0, 100.0, 100.0, 0);
        let entry2 = make_entry(2, 25.0, 25.0, 100.0, 100.0, 1);

        index.rebuild(&[entry1, entry2]);

        // Point in overlap should return both
        let hits: Vec<_> = index.query_all_at_point(Point::new(50.0, 50.0)).collect();
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn query_point_with_caps_filters_by_capability() {
        let mut idx = SpatialIndex::new();
        let r = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let click_only = SpatialEntry::with_caps(
            ElementId::new(),
            r,
            Arc::from(&[0usize][..]),
            0,
            HitCaps::CLICK,
        );
        let scroll_only = SpatialEntry::with_caps(
            ElementId::new(),
            r,
            Arc::from(&[1usize][..]),
            1,
            HitCaps::SCROLL,
        );
        idx.rebuild(&[click_only, scroll_only]);

        let p = Point::new(50.0, 50.0);
        assert_eq!(
            idx.query_point_with_caps(p, HitCaps::SCROLL)
                .map(|e| e.z_order),
            Some(1)
        );
        assert_eq!(
            idx.query_point_with_caps(p, HitCaps::CLICK)
                .map(|e| e.z_order),
            Some(0)
        );
        assert!(idx.query_point_with_caps(p, HitCaps::OPAQUE).is_none());
        // A combined mask finds the topmost of either.
        assert_eq!(
            idx.query_point_with_caps(p, HitCaps::SCROLL | HitCaps::CLICK)
                .map(|e| e.z_order),
            Some(1)
        );
    }
}
