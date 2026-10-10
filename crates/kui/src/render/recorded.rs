//! Recorded primitive metadata for retained rendering diffing.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// The identity of one capture of a boundary's primitives.
///
/// A producer that keeps a boundary's primitives across frames
/// ([`RepaintBoundary`](crate::composites::RepaintBoundary), or a custom
/// cache built on
/// [`RenderContext::with_repaint_boundary_slice`](super::RenderContext::with_repaint_boundary_slice))
/// takes a new id from [`Self::next`] each time it captures them, keeps the
/// id with the captured primitives, and puts it on every slice it emits from
/// that capture: the `cache_hit = false` slice of the frame that captured,
/// and each `cache_hit = true` slice that replays the capture afterwards,
/// with or without a `replay_delta`.
///
/// The id is what lets a consumer that keeps state per boundary trust a
/// `cache_hit = true` slice. `cache_hit` compares a slice with the frame the
/// producer emitted before it, and a consumer does not see every frame: the
/// frame mailbox drops frames, the compositor skips frames, and a boundary
/// rendered inside a blur, a compositing group or another boundary re-captures
/// without emitting a slice at all. Two slices with the same id replay the
/// same capture, whatever happened in between. A slice whose id differs from
/// the one a consumer retained its state from must not be answered from that
/// state.
///
/// Ids are process-wide, never zero, and never reused: [`Self::next`] is the
/// only way to make one. A producer must not put an id on a capture other
/// than the one it was taken for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoundaryCaptureId(NonZeroU64);

impl BoundaryCaptureId {
    /// Take the id of a new capture.
    ///
    /// One relaxed atomic increment: no allocation and no lock. The counter is
    /// 64 bits wide, so at one capture per nanosecond it would take 584 years
    /// to wrap.
    #[inline]
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        loop {
            // Zero is skipped, so that a wrapped counter still never yields it.
            if let Some(id) = NonZeroU64::new(NEXT.fetch_add(1, Ordering::Relaxed)) {
                return Self(id);
            }
        }
    }

    /// The id as an integer, for logs and diagnostics. Never zero.
    #[inline]
    pub const fn get(self) -> u64 {
        self.0.get()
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
/// The GPU renderer cannot compare bytes: it keeps tessellated geometry,
/// not primitives. It trusts a cache hit by `capture_id` instead. Each
/// capture of a boundary's primitives has its own id, every slice emitted
/// from a capture carries it, and the renderer replays the geometry it
/// retained only for a slice of the capture that geometry was tessellated
/// from. See [`BoundaryCaptureId`].
///
/// Wave 1 Phase 6 adds `replay_delta`: when a cache-hit slice is replayed
/// under an outer transform that drifts from the captured frame's outer
/// transform, the boundary annotates the slice with the delta so the
/// renderer can composite the cached vertices under the current frame's
/// position without re-tessellation. `None` means identity (or non-cache-
/// hit, where the primitives encode the current frame's transform
/// directly).
///
/// A slice that carries a delta holds primitives positioned where the
/// boundary was captured, so every consumer that draws it must apply the
/// delta. The GPU renderer does so on each of its paths: the replay of
/// retained geometry, the frame that populates it, and the uncached draw
/// of a slice it does not (or not yet) retain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundarySlice {
    /// Owning `RepaintBoundary` element id.
    pub boundary_id: ElementId,
    /// The capture this slice's primitives come from: a new id on the slice
    /// that captured them (`cache_hit = false`), the same id on every slice
    /// that replays that capture. See [`BoundaryCaptureId`].
    pub capture_id: BoundaryCaptureId,
    /// First primitive index in the flat stream (inclusive).
    pub start: usize,
    /// One past the last primitive index (exclusive).
    pub end: usize,
    /// True when the slice was replayed from the boundary's cache and is
    /// byte-identical to the producer's previous frame emission. Consumers
    /// must verify against their own retained frame before skipping work:
    /// by comparing the bytes, or by `capture_id`.
    pub cache_hit: bool,
    /// Outer-transform delta from the captured frame to the current
    /// frame, for cache-hit slices replayed under a drifting outer
    /// transform. Always a pure translation. `None` means identity /
    /// not-applicable.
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

    /// PF-1: a capture id is never zero, and one thread sees them grow.
    #[test]
    fn capture_ids_are_never_zero_and_grow() {
        let mut previous = BoundaryCaptureId::next();
        assert_ne!(previous.get(), 0);
        for _ in 0..1_000 {
            let next = BoundaryCaptureId::next();
            assert!(next.get() > previous.get(), "{next:?} after {previous:?}");
            previous = next;
        }
    }

    /// PF-1: no two captures share an id, whichever threads take them.
    #[test]
    fn capture_ids_are_never_reused_across_threads() {
        let takers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..2_000)
                        .map(|_| BoundaryCaptureId::next())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        for taker in takers {
            for id in taker.join().expect("the taker thread finished") {
                assert!(seen.insert(id), "{id:?} was handed out twice");
            }
        }
        assert_eq!(seen.len(), 8_000);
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
