//! Recorded primitive metadata for retained rendering diffing.

use std::sync::Arc;

use crate::interaction::ElementId;
use crate::layout::Transform2D;

use super::Primitive;
use super::layer::Layer;

/// Stable owner scope for a recorded render primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimitiveScope {
    /// Primitive was emitted outside an element with a stable id.
    Root,
    /// Primitive was emitted while rendering a framework element.
    Element(ElementId),
}

/// Stable identity for a primitive within one rendered frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PrimitiveId {
    scope: PrimitiveScope,
    local_key: u64,
}

impl PrimitiveId {
    /// Create a primitive id from its owner scope and local key.
    #[inline]
    pub const fn new(scope: PrimitiveScope, local_key: u64) -> Self {
        Self { scope, local_key }
    }

    /// Create a root-scoped primitive id.
    #[inline]
    pub const fn root(local_key: u64) -> Self {
        Self::new(PrimitiveScope::Root, local_key)
    }

    /// Create an element-scoped primitive id.
    #[inline]
    pub const fn element(element_id: ElementId, local_key: u64) -> Self {
        Self::new(PrimitiveScope::Element(element_id), local_key)
    }

    /// Return the owner scope.
    #[inline]
    pub const fn scope(self) -> PrimitiveScope {
        self.scope
    }

    /// Return the primitive's local key within its owner scope.
    #[inline]
    pub const fn local_key(self) -> u64 {
        self.local_key
    }
}

/// Contiguous slice of recorded primitives produced by a single
/// `RepaintBoundary`.
///
/// Slices let the damage tracker iterate per-boundary instead of running
/// a flat O(N) diff over the entire primitive stream. A slice with
/// `cache_hit = true` was replayed verbatim from the boundary's primitive
/// cache, so it is byte-identical to the producer's previous emission.
/// Because the frame mailbox may drop that previous emission, the damage
/// tracker verifies the bytes against its last consumed slice before it
/// skips the diff.
///
/// Wave 1 Phase 6 adds `replay_delta`: when a cache-hit slice is replayed
/// under an outer transform that drifts from the captured frame's outer
/// transform, the boundary annotates the slice with the delta so the
/// renderer can composite the cached vertices under the current frame's
/// position without re-tessellation. `None` means identity (or non-cache-
/// hit, where the primitives encode the current frame's transform
/// directly). The first consumer is the boundary geometry-cache replay
/// path (Phase 6.4); until that lands, the field is ignored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundarySlice {
    /// Owning `RepaintBoundary` element id.
    pub boundary_id: ElementId,
    /// First primitive index in the flat stream (inclusive).
    pub start: usize,
    /// One past the last primitive index (exclusive).
    pub end: usize,
    /// True when the slice was replayed from the boundary's cache and is
    /// byte-identical to the producer's previous frame emission. Consumers
    /// must verify against their own retained frame before skipping work.
    pub cache_hit: bool,
    /// Outer-transform delta from the captured frame to the current
    /// frame, for cache-hit slices replayed under a drifting outer
    /// transform. `None` means identity / not-applicable.
    pub replay_delta: Option<Transform2D>,
}

impl BoundarySlice {
    /// Number of primitives covered by this slice.
    #[inline]
    pub const fn len(self) -> usize {
        self.end - self.start
    }

    /// Whether this slice covers no primitives.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.end == self.start
    }
}

/// Borrowed recorded primitive stream.
#[derive(Debug, Clone, Copy)]
pub struct RecordedPrimitives<'a> {
    primitives: &'a [Primitive],
    ids: &'a [PrimitiveId],
    boundary_slices: &'a [BoundarySlice],
    layer_tree: Option<&'a Arc<Layer>>,
}

impl<'a> RecordedPrimitives<'a> {
    /// Create a borrowed recorded primitive stream with no boundary slice
    /// annotations and no layer tree.
    #[inline]
    pub fn new(primitives: &'a [Primitive], ids: &'a [PrimitiveId]) -> Self {
        Self::with_boundaries(primitives, ids, &[])
    }

    /// Create a borrowed recorded primitive stream annotated with per-
    /// `RepaintBoundary` slices but no layer tree.
    #[inline]
    pub fn with_boundaries(
        primitives: &'a [Primitive],
        ids: &'a [PrimitiveId],
        boundary_slices: &'a [BoundarySlice],
    ) -> Self {
        Self::with_layer_tree(primitives, ids, boundary_slices, None)
    }

    /// Create a borrowed recorded primitive stream annotated with both
    /// per-`RepaintBoundary` slices and an optional Phase 3 layer tree.
    ///
    /// `layer_tree` is `Some` when at least one boundary submitted a
    /// layer via [`RenderContext::submit_boundary_layer`][rc]; the
    /// damage pipeline then dispatches to `LayerTreeDiffer` instead of
    /// the flat `PrimitiveDamageTracker`.
    ///
    /// [rc]: crate::render::RenderContext::submit_boundary_layer
    #[inline]
    pub fn with_layer_tree(
        primitives: &'a [Primitive],
        ids: &'a [PrimitiveId],
        boundary_slices: &'a [BoundarySlice],
        layer_tree: Option<&'a Arc<Layer>>,
    ) -> Self {
        debug_assert_eq!(
            primitives.len(),
            ids.len(),
            "recorded primitive ids must match primitive count"
        );
        Self {
            primitives,
            ids,
            boundary_slices,
            layer_tree,
        }
    }

    /// Return the raw primitive list for GPU rendering.
    #[inline]
    pub const fn primitives(self) -> &'a [Primitive] {
        self.primitives
    }

    /// Return stable primitive ids matching [`Self::primitives`].
    #[inline]
    pub const fn ids(self) -> &'a [PrimitiveId] {
        self.ids
    }

    /// Return the boundary slice annotations for this frame, ordered by
    /// `start` index. The slices are non-overlapping at the top level
    /// (nested boundaries inside a cache-hit outer slice are not
    /// annotated separately, since their render code did not run).
    #[inline]
    pub const fn boundary_slices(self) -> &'a [BoundarySlice] {
        self.boundary_slices
    }

    /// Return the Phase 3 layer tree assembled from this frame's
    /// `RepaintBoundary` submissions, or `None` if no boundaries
    /// emitted layers (in which case the legacy
    /// `PrimitiveDamageTracker` is the diff driver).
    #[inline]
    pub const fn layer_tree(self) -> Option<&'a Arc<Layer>> {
        self.layer_tree
    }

    /// Number of recorded primitives.
    #[inline]
    pub const fn len(self) -> usize {
        self.primitives.len()
    }

    /// Whether no primitives were recorded.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.primitives.is_empty()
    }

    /// Iterate over id/primitive pairs.
    #[inline]
    pub fn iter(self) -> impl Iterator<Item = (PrimitiveId, &'a Primitive)> + 'a {
        self.ids.iter().copied().zip(self.primitives.iter())
    }
}

#[cfg(test)]
mod tests {
    use crate::interaction::ElementId;
    use crate::layout::Rect;
    use crate::style::Color;

    use super::*;

    #[test]
    fn primitive_id_accessors_return_scope_and_key() {
        let element_id = ElementId::from_raw(42);
        let id = PrimitiveId::element(element_id, 7);

        assert_eq!(id.scope(), PrimitiveScope::Element(element_id));
        assert_eq!(id.local_key(), 7);
        assert_eq!(PrimitiveId::root(3).scope(), PrimitiveScope::Root);
        assert_eq!(PrimitiveId::new(PrimitiveScope::Root, 5).local_key(), 5);
    }

    #[test]
    fn recorded_primitives_expose_borrowed_stream() {
        let primitives = [
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(20.0, 0.0, 5.0, 5.0), Color::BLUE),
        ];
        let ids = [PrimitiveId::root(0), PrimitiveId::root(1)];
        let recorded = RecordedPrimitives::new(&primitives, &ids);

        assert_eq!(recorded.len(), 2);
        assert!(!recorded.is_empty());
        assert_eq!(recorded.primitives(), primitives.as_slice());
        assert_eq!(recorded.ids(), ids.as_slice());
        assert_eq!(
            recorded
                .iter()
                .map(|(id, primitive)| (id, primitive.bounds()))
                .collect::<Vec<_>>(),
            vec![
                (PrimitiveId::root(0), primitives[0].bounds()),
                (PrimitiveId::root(1), primitives[1].bounds()),
            ]
        );
    }

    #[test]
    fn recorded_primitives_reports_empty_stream() {
        let primitives = [];
        let ids = [];
        let recorded = RecordedPrimitives::new(&primitives, &ids);

        assert_eq!(recorded.len(), 0);
        assert!(recorded.is_empty());
        assert!(recorded.iter().next().is_none());
    }

    #[test]
    fn recorded_primitives_with_layer_tree_carries_borrowed_arc() {
        use crate::render::layer::Layer;
        let primitives = [Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::RED,
        )];
        let ids = [PrimitiveId::root(0)];
        let layer = Layer::container(ElementId::from_raw(1), vec![]);
        let recorded = RecordedPrimitives::with_layer_tree(&primitives, &ids, &[], Some(&layer));

        let tree = recorded.layer_tree().expect("layer tree present");
        assert!(std::sync::Arc::ptr_eq(tree, &layer));
    }

    #[test]
    fn recorded_primitives_default_layer_tree_is_none() {
        let primitives = [];
        let ids = [];
        let recorded = RecordedPrimitives::new(&primitives, &ids);
        assert!(recorded.layer_tree().is_none());

        let recorded_with_slices = RecordedPrimitives::with_boundaries(&primitives, &ids, &[]);
        assert!(recorded_with_slices.layer_tree().is_none());
    }
}
