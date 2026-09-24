//! Retained layer tree for damage diffing (Phase 3 of the Flutter-parity
//! damage architecture).
//!
//! The renderer's primary input is still the flat `Vec<Primitive>` stream
//! (`RecordedPrimitives::primitives`). Alongside that stream, the
//! framework now builds an `Arc<Layer>` tree that mirrors the
//! `RepaintBoundary` / group-helper structure. Consecutive frames share
//! `Arc<Layer>` instances for clean subtrees, so [`LayerTreeDiffer`] can
//! use `Arc::ptr_eq` as a zero-cost cache-hit signal: pointer-equal
//! subtrees produce zero damage without any recursion.
//!
//! See the Phase 4 raster-cache GPU design in
//! `wiki/engineering/kui/adr/adr-002-complete-raster-cache-gpu-path.md`.

mod diff;

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::interaction::ElementId;
use crate::layout::{EdgeInsets, Point, Rect, Transform2D};

use super::Primitive;
use super::primitives::GroupEffect;
use super::property_tree::{PropertyNodeRefs, PropertyTreeSet};
use super::recorded::PrimitiveId;

pub use diff::{LayerDiffStats, LayerTreeDiffer};

/// Resolved cumulative property state for a layer.
///
/// `PropertyNodeRefs` are per-frame IDs into a [`PropertyTreeSet`]; the tree
/// is cleared at the start of each frame, so `TransformNodeId(N)` in frame
/// N-1 has no semantic relation to `TransformNodeId(N)` in frame N. To
/// compare property state across frames the differ needs the *resolved*
/// values flattened out of the tree at layer-construction time, and
/// `LayerProperties` carries that snapshot.
///
/// Populated by [`LayerProperties::resolve`] from the active
/// [`PropertyTreeSet`] + a [`PropertyNodeRefs`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerProperties {
    /// Cumulative world transform (composition of all ancestor transforms).
    pub world_transform: Transform2D,
    /// Cumulative world-space clip rect. `None` means unclipped.
    pub world_clip: Option<Rect>,
    /// Cumulative opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Cumulative scroll offset.
    pub scroll_offset: Point,
}

impl LayerProperties {
    /// Root property snapshot: identity transform, unclipped, full opacity,
    /// zero scroll. Matches what [`PropertyNodeRefs::ROOT`] resolves to in
    /// a fresh [`PropertyTreeSet`].
    pub const ROOT: Self = Self {
        world_transform: Transform2D::IDENTITY,
        world_clip: None,
        opacity: 1.0,
        scroll_offset: Point::ZERO,
    };

    /// Resolve property refs into a flattened snapshot against `trees`.
    #[must_use]
    pub fn resolve(refs: PropertyNodeRefs, trees: &PropertyTreeSet) -> Self {
        Self {
            world_transform: trees.transform_world(refs.transform),
            world_clip: trees.clip_world(refs.clip),
            opacity: trees.effect_opacity(refs.effect),
            scroll_offset: trees.scroll_offset(refs.scroll),
        }
    }
}

/// Phase 4 raster-cache promotion state stored inline on every layer.
///
/// The differ bumps this counter each frame the layer matches its
/// predecessor via `Arc::ptr_eq`. ADR-002 (Phase 4 read side) consumes
/// the boundary-geometry-cache analogue of this counter
/// (`BoundaryGeometryCache::consecutive_cache_hits`) to decide
/// promotion; the layer-tree counter is retained as a forward-looking
/// signal for the Wave C `per-tile rasterization` ADR-009 path.
///
/// Values:
/// - `0`: layer is fresh or just changed. No promotion candidate.
/// - `1..=PROMOTION_THRESHOLD - 1`: stable for that many consecutive frames.
/// - `PROMOTION_THRESHOLD..=PROMOTED_SENTINEL - 1`: still counting (capped at
///   `PROMOTED_SENTINEL - 1` so the count never collides with `Promoted`).
/// - `PROMOTED_SENTINEL`: the raster cache holds a texture for this layer.
pub mod raster_cache_state {
    /// Number of stable frames before a layer is eligible for raster
    /// promotion. Phase 4 reads this; Phase 3 only writes the counter.
    pub const PROMOTION_THRESHOLD: u8 = 3;
    /// Sentinel meaning "the raster cache holds a texture for this layer".
    pub const PROMOTED_SENTINEL: u8 = u8::MAX;
}

/// One node in the retained render layer tree.
///
/// Layers are immutable apart from the interior-mutable
/// `raster_cache_state`. They are shared across frames via `Arc<Layer>`
/// — `RepaintBoundary` cache hits return the same `Arc` they returned
/// last frame, making `Arc::ptr_eq` the cache-hit signal for the
/// differ.
#[derive(Debug)]
pub struct Layer {
    /// Stable identity of the producing element. For `RepaintBoundary`
    /// leaves this is the boundary's `ElementId`; for synthesised
    /// container/effect layers it's a stable id derived from the
    /// producing helper.
    pub id: ElementId,
    /// Axis-aligned union of all painted bounds covered by this layer
    /// and its descendants, including effect outsets.
    pub paint_bounds: Rect,
    /// Active render property nodes for this layer.
    ///
    /// Existing constructors default this to root refs so the current
    /// primitive-stream renderer remains unchanged. Future property-tree
    /// integration can route transform / clip / effect / scroll changes
    /// through this field without changing layer identity.
    pub property_refs: PropertyNodeRefs,
    /// Resolved cumulative properties for this layer, flattened out of the
    /// active [`PropertyTreeSet`] at construction time. This is the
    /// cross-frame-comparable signal [`LayerTreeDiffer`] uses to detect
    /// property-only changes when content arcs are pointer-equal.
    pub properties: LayerProperties,
    /// Layer body — primitives at a leaf, child layers at a container,
    /// or a wrapped effect.
    pub content: LayerContent,
    /// Phase 4 raster-cache promotion state. See
    /// [`raster_cache_state`].
    pub raster_cache_state: AtomicU8,
}

impl Layer {
    /// Construct a `Picture` leaf layer with root properties.
    #[must_use]
    pub fn picture(
        id: ElementId,
        paint_bounds: Rect,
        primitives: Arc<[Primitive]>,
        ids: Arc<[PrimitiveId]>,
    ) -> Arc<Self> {
        Self::picture_with_properties(
            id,
            paint_bounds,
            primitives,
            ids,
            PropertyNodeRefs::ROOT,
            LayerProperties::ROOT,
        )
    }

    /// Construct a `Picture` leaf layer with explicit property refs and
    /// their resolved snapshot. Callers that have a [`PropertyTreeSet`]
    /// can use [`LayerProperties::resolve`] to populate `properties`.
    #[must_use]
    pub fn picture_with_properties(
        id: ElementId,
        paint_bounds: Rect,
        primitives: Arc<[Primitive]>,
        ids: Arc<[PrimitiveId]>,
        property_refs: PropertyNodeRefs,
        properties: LayerProperties,
    ) -> Arc<Self> {
        debug_assert_eq!(
            primitives.len(),
            ids.len(),
            "picture primitives and ids must match length"
        );
        Arc::new(Self {
            id,
            paint_bounds,
            property_refs,
            properties,
            content: LayerContent::Picture { primitives, ids },
            raster_cache_state: AtomicU8::new(0),
        })
    }

    /// Construct a `Container` layer with root properties.
    ///
    /// The container's `paint_bounds` are computed as the union of all
    /// children's `paint_bounds`. Pass an empty `Rect` if `children`
    /// is empty.
    #[must_use]
    pub fn container(id: ElementId, children: Vec<Arc<Self>>) -> Arc<Self> {
        Self::container_with_properties(id, children, PropertyNodeRefs::ROOT, LayerProperties::ROOT)
    }

    /// Construct a `Container` layer with explicit property refs and
    /// their resolved snapshot.
    #[must_use]
    pub fn container_with_properties(
        id: ElementId,
        children: Vec<Arc<Self>>,
        property_refs: PropertyNodeRefs,
        properties: LayerProperties,
    ) -> Arc<Self> {
        let paint_bounds = union_bounds(children.iter().map(|c| c.paint_bounds));
        Arc::new(Self {
            id,
            paint_bounds,
            property_refs,
            properties,
            content: LayerContent::Container { children },
            raster_cache_state: AtomicU8::new(0),
        })
    }

    /// Construct an `Effect` wrapper around a single child layer with root
    /// properties.
    ///
    /// The wrapper's `paint_bounds` extend the child's by the effect's
    /// `padding()` outset (matters for Gaussian blur and other effects
    /// that paint outside their group's primitive bounds).
    #[must_use]
    pub fn effect(id: ElementId, kind: GroupEffect, child: Arc<Self>) -> Arc<Self> {
        Self::effect_with_properties(
            id,
            kind,
            child,
            PropertyNodeRefs::ROOT,
            LayerProperties::ROOT,
        )
    }

    /// Construct an `Effect` layer with explicit property refs and their
    /// resolved snapshot.
    #[must_use]
    pub fn effect_with_properties(
        id: ElementId,
        kind: GroupEffect,
        child: Arc<Self>,
        property_refs: PropertyNodeRefs,
        properties: LayerProperties,
    ) -> Arc<Self> {
        let padding = kind.padding();
        let paint_bounds = child.paint_bounds.outset(EdgeInsets::all(padding));
        Arc::new(Self {
            id,
            paint_bounds,
            property_refs,
            properties,
            content: LayerContent::Effect { kind, child },
            raster_cache_state: AtomicU8::new(0),
        })
    }

    /// Rebuild this layer with a fresh per-frame property snapshot,
    /// sharing the content `Arc`s (audit D2).
    ///
    /// Used by `RepaintBoundary` cache hits when the resolved ancestor
    /// properties drifted since capture: resubmitting the captured
    /// `Arc<Layer>` verbatim would let [`LayerTreeDiffer`]'s `Arc::ptr_eq`
    /// fast path report zero damage and freeze the boundary at its
    /// captured position. The rebuilt layer shares `primitives` / `ids`
    /// (or children / effect child) by `Arc::clone`, so the differ's
    /// content ptr-eq check still hits and it takes the property-only
    /// diff path instead.
    ///
    /// `paint_bounds` is a world-space AABB with the OLD snapshot's
    /// `world_transform` baked in (it was computed from primitives that
    /// carry the capture-time transform), so it is remapped through
    /// `new_world ∘ old_world⁻¹`. Returns `None` when the old world
    /// transform is singular and the remap is impossible — callers must
    /// treat that as a cache miss (re-capture is always correct).
    ///
    /// The rebuilt layer's `raster_cache_state` restarts at 0: its
    /// properties just changed, so it is by definition not stable.
    #[must_use]
    pub fn with_properties(
        &self,
        property_refs: PropertyNodeRefs,
        properties: LayerProperties,
    ) -> Option<Arc<Self>> {
        let old_world = self.properties.world_transform;
        let new_world = properties.world_transform;
        let paint_bounds = if old_world == new_world {
            self.paint_bounds
        } else {
            // `a.then(&b)` applies `b` first: old-world coords →
            // capture-local (old⁻¹) → new-world. `transform_rect`
            // produces the conservative AABB of the mapped corners.
            let delta = new_world.then(&old_world.inverse()?);
            delta.transform_rect(self.paint_bounds)
        };
        let content = match &self.content {
            LayerContent::Picture { primitives, ids } => LayerContent::Picture {
                primitives: Arc::clone(primitives),
                ids: Arc::clone(ids),
            },
            LayerContent::Container { children } => LayerContent::Container {
                children: children.clone(),
            },
            LayerContent::Effect { kind, child } => LayerContent::Effect {
                kind: kind.clone(),
                child: Arc::clone(child),
            },
        };
        Some(Arc::new(Self {
            id: self.id,
            paint_bounds,
            property_refs,
            properties,
            content,
            raster_cache_state: AtomicU8::new(0),
        }))
    }

    /// Bump the raster-cache stable-frames counter. Called by the differ
    /// when this layer matched its predecessor via `Arc::ptr_eq`.
    ///
    /// Saturates at `PROMOTED_SENTINEL - 1` so a count never collides
    /// with the `Promoted` sentinel. Once the cache flips a layer to
    /// `PROMOTED_SENTINEL` it stays there until invalidated.
    pub fn bump_stable_count(&self) {
        let _ =
            self.raster_cache_state
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                    if current == raster_cache_state::PROMOTED_SENTINEL {
                        None
                    } else if current >= raster_cache_state::PROMOTED_SENTINEL - 1 {
                        Some(raster_cache_state::PROMOTED_SENTINEL - 1)
                    } else {
                        Some(current + 1)
                    }
                });
    }

    /// Current raster-cache state value. Phase 4 reads this to decide
    /// promotion eligibility.
    #[inline]
    #[must_use]
    pub fn raster_cache_state(&self) -> u8 {
        self.raster_cache_state.load(Ordering::Relaxed)
    }
}

/// Layer body. Three variants matching Flutter's `flow::Layer` shape.
#[derive(Debug)]
pub enum LayerContent {
    /// Leaf node: a contiguous run of primitives produced by one
    /// `RepaintBoundary` (or the root when no boundaries are active).
    ///
    /// `primitives` and `ids` are shared `Arc<[T]>` slices so the same
    /// allocations can flow across frames when a boundary's cache
    /// hits.
    Picture {
        /// The recorded primitives this leaf paints, in emission order.
        primitives: Arc<[Primitive]>,
        /// Stable ids matching `primitives` 1:1.
        ids: Arc<[PrimitiveId]>,
    },
    /// Internal node: ordered child layers. Used at the root to hold
    /// per-boundary `Picture` leaves and inside group helpers to hold
    /// nested layers.
    Container {
        /// Children in painting order (back to front).
        children: Vec<Arc<Layer>>,
    },
    /// Effect wrapper: one child layer with a `GroupEffect` applied
    /// (blur, mask, drawing-group, etc.). Effect outset is baked into
    /// the enclosing `Layer::paint_bounds` so the differ doesn't have
    /// to re-derive it.
    Effect {
        /// The applied effect.
        kind: GroupEffect,
        /// Single child the effect wraps.
        child: Arc<Layer>,
    },
}

/// Axis-aligned union of an iterator of rectangles. Returns
/// `Rect::ZERO` (origin + zero size) when the iterator is empty.
fn union_bounds<I: IntoIterator<Item = Rect>>(rects: I) -> Rect {
    let mut iter = rects.into_iter();
    let Some(first) = iter.next() else {
        return Rect::ZERO;
    };
    iter.fold(first, |acc, r| acc.union(&r))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::interaction::ElementId;
    use crate::layout::Rect;
    use crate::render::Primitive;
    use crate::render::primitives::GroupEffect;
    use crate::render::recorded::PrimitiveId;
    use crate::style::Color;

    use super::raster_cache_state::PROMOTED_SENTINEL;
    use super::{Layer, LayerContent, LayerProperties};

    fn rect_primitive(x: f32, y: f32, w: f32, h: f32) -> Primitive {
        Primitive::filled_rect(Rect::from_xywh(x, y, w, h), Color::RED)
    }

    #[test]
    fn picture_leaf_stores_primitive_arrays_and_bounds() {
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 10.0, 5.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let layer = Layer::picture(
            ElementId::from_raw(1),
            Rect::from_xywh(0.0, 0.0, 10.0, 5.0),
            primitives.clone(),
            ids.clone(),
        );

        assert_eq!(layer.paint_bounds, Rect::from_xywh(0.0, 0.0, 10.0, 5.0));
        assert_eq!(layer.property_refs, crate::render::PropertyNodeRefs::ROOT);
        match &layer.content {
            LayerContent::Picture {
                primitives: p,
                ids: i,
            } => {
                assert!(Arc::ptr_eq(p, &primitives));
                assert!(Arc::ptr_eq(i, &ids));
            }
            _ => panic!("expected Picture leaf"),
        }
    }

    #[test]
    fn picture_leaf_can_store_explicit_property_refs() {
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 10.0, 5.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let mut trees = crate::render::PropertyTreeSet::new();
        let transform = trees.append_transform(
            crate::render::TransformNodeId::ROOT,
            crate::layout::Transform2D::translate(5.0, 0.0),
            None,
        );
        let refs = crate::render::PropertyNodeRefs {
            transform,
            ..crate::render::PropertyNodeRefs::ROOT
        };

        let properties = LayerProperties::resolve(refs, &trees);
        let layer = Layer::picture_with_properties(
            ElementId::from_raw(1),
            Rect::from_xywh(0.0, 0.0, 10.0, 5.0),
            primitives,
            ids,
            refs,
            properties,
        );

        assert_eq!(layer.property_refs, refs);
        assert_eq!(layer.properties, properties);
        assert_eq!(
            layer.properties.world_transform,
            crate::layout::Transform2D::translate(5.0, 0.0)
        );
    }

    #[test]
    fn with_properties_shares_content_arcs_and_remaps_paint_bounds() {
        // Audit D2: the rebuilt layer must share the Picture content
        // Arcs (so the differ's inner ptr-eq fires) and remap the
        // world-space paint_bounds through new ∘ old⁻¹.
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 10.0, 5.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let layer = Layer::picture(
            ElementId::from_raw(1),
            Rect::from_xywh(0.0, 0.0, 10.0, 5.0),
            primitives.clone(),
            ids.clone(),
        );

        let new_properties = LayerProperties {
            world_transform: crate::layout::Transform2D::translate(10.0, 20.0),
            ..LayerProperties::ROOT
        };
        let rebuilt = layer
            .with_properties(crate::render::PropertyNodeRefs::ROOT, new_properties)
            .expect("identity old transform is invertible");

        assert_eq!(rebuilt.id, layer.id);
        assert_eq!(rebuilt.properties, new_properties);
        assert_eq!(
            rebuilt.paint_bounds,
            Rect::from_xywh(10.0, 20.0, 10.0, 5.0),
            "paint_bounds must move to the new world position",
        );
        assert_eq!(rebuilt.raster_cache_state(), 0);
        match &rebuilt.content {
            LayerContent::Picture {
                primitives: p,
                ids: i,
            } => {
                assert!(Arc::ptr_eq(p, &primitives), "primitives Arc must be shared");
                assert!(Arc::ptr_eq(i, &ids), "ids Arc must be shared");
            }
            _ => panic!("expected Picture leaf"),
        }
    }

    #[test]
    fn with_properties_remaps_from_non_identity_capture_snapshot() {
        // Capture at translate(100, 0); drift to translate(40, 30). The
        // remap must chain through the inverse of the OLD snapshot:
        // bounds captured at x=100 land at x=40.
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(100.0, 0.0, 10.0, 5.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let captured_properties = LayerProperties {
            world_transform: crate::layout::Transform2D::translate(100.0, 0.0),
            ..LayerProperties::ROOT
        };
        let layer = Layer::picture_with_properties(
            ElementId::from_raw(1),
            Rect::from_xywh(100.0, 0.0, 10.0, 5.0),
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            captured_properties,
        );

        let new_properties = LayerProperties {
            world_transform: crate::layout::Transform2D::translate(40.0, 30.0),
            ..LayerProperties::ROOT
        };
        let rebuilt = layer
            .with_properties(crate::render::PropertyNodeRefs::ROOT, new_properties)
            .expect("translate transforms are invertible");

        assert_eq!(rebuilt.paint_bounds, Rect::from_xywh(40.0, 30.0, 10.0, 5.0));
    }

    #[test]
    fn with_properties_keeps_paint_bounds_when_transform_is_unchanged() {
        // A clip/opacity/scroll-only property change leaves the world
        // transform alone, so paint_bounds must be carried over verbatim
        // (no inversion required).
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 10.0, 5.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let layer = Layer::picture(
            ElementId::from_raw(1),
            Rect::from_xywh(0.0, 0.0, 10.0, 5.0),
            primitives,
            ids,
        );

        let new_properties = LayerProperties {
            opacity: 0.5,
            ..LayerProperties::ROOT
        };
        let rebuilt = layer
            .with_properties(crate::render::PropertyNodeRefs::ROOT, new_properties)
            .expect("unchanged transform never needs an inverse");

        assert_eq!(rebuilt.paint_bounds, layer.paint_bounds);
        assert_eq!(rebuilt.properties.opacity, 0.5);
    }

    #[test]
    fn with_properties_remap_composes_old_inverse_before_new_world() {
        // ORDER-PINNING (D2 spec review): the sibling remap tests use
        // pure translations, which COMMUTE — a flipped composition
        // (old⁻¹ ∘ new instead of new ∘ old⁻¹) passes all of them.
        // Scale and translate do NOT commute, so this fixture
        // distinguishes the two orders. `a.then(&b)` applies `b`
        // first, so `new.then(&old.inverse())` = new ∘ old⁻¹.
        //
        //   old = scale(2)                       (capture snapshot)
        //   new = scale(2).then(translate(10,0)) i.e. new·v = 2v + (20, 0)
        //   paint_bounds = (0, 0, 20, 10)        old-world AABB of local (0, 0, 10, 5)
        //
        //   correct  new ∘ old⁻¹: w ↦ 2·(w/2) + (20, 0) = w + (20, 0) → (20, 0, 20, 10)
        //   flipped  old⁻¹ ∘ new: w ↦ (2w + (20, 0))/2  = w + (10, 0) → (10, 0, 20, 10)
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 20.0, 10.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let captured = LayerProperties {
            world_transform: crate::layout::Transform2D::scale(2.0, 2.0),
            ..LayerProperties::ROOT
        };
        let layer = Layer::picture_with_properties(
            ElementId::from_raw(1),
            Rect::from_xywh(0.0, 0.0, 20.0, 10.0),
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            captured,
        );

        let new_properties = LayerProperties {
            world_transform: crate::layout::Transform2D::scale(2.0, 2.0)
                .then(&crate::layout::Transform2D::translate(10.0, 0.0)),
            ..LayerProperties::ROOT
        };
        let rebuilt = layer
            .with_properties(crate::render::PropertyNodeRefs::ROOT, new_properties)
            .expect("scale(2) is invertible");

        assert_eq!(
            rebuilt.paint_bounds,
            Rect::from_xywh(20.0, 0.0, 20.0, 10.0),
            "remap must apply old⁻¹ FIRST, then the new world transform; \
             the flipped composition would land at (10, 0, 20, 10)",
        );
    }

    #[test]
    fn with_properties_remap_under_rotation_covers_all_four_corners() {
        // ORDER-PINNING companion (D2 spec review): a 45° drift over a
        // non-identity capture snapshot. Pins BOTH the composition
        // order (rotation ∘ translation does not commute) and the
        // conservative AABB: `transform_rect` must cover all four
        // mapped corners, growing the 10×10 bounds to (10·√2)×(10·√2).
        //
        //   old = translate(20, 0)            paint_bounds (20, 0, 10, 10)
        //   new = rotate(45°).then(translate(20, 0))
        //
        //   correct  new ∘ old⁻¹ maps the bounds corners to
        //     (14.1421, 14.1421), (21.2132, 21.2132),
        //     (7.0711, 21.2132), (14.1421, 28.2843)
        //     → AABB (7.0711, 14.1421, 14.1421, 14.1421)
        //   flipped  old⁻¹ ∘ new would give
        //     → AABB (1.2132, 28.2843, 14.1421, 14.1421)
        use crate::layout::Transform2D;

        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(20.0, 0.0, 10.0, 10.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let captured = LayerProperties {
            world_transform: Transform2D::translate(20.0, 0.0),
            ..LayerProperties::ROOT
        };
        let layer = Layer::picture_with_properties(
            ElementId::from_raw(1),
            Rect::from_xywh(20.0, 0.0, 10.0, 10.0),
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            captured,
        );

        let new_properties = LayerProperties {
            world_transform: Transform2D::rotate(std::f32::consts::FRAC_PI_4)
                .then(&Transform2D::translate(20.0, 0.0)),
            ..LayerProperties::ROOT
        };
        let rebuilt = layer
            .with_properties(crate::render::PropertyNodeRefs::ROOT, new_properties)
            .expect("translate(20, 0) is invertible");

        let expected = Rect::from_xywh(7.071_068, 14.142_136, 14.142_136, 14.142_136);
        let actual = rebuilt.paint_bounds;
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert!(
            close(actual.origin.x, expected.origin.x)
                && close(actual.origin.y, expected.origin.y)
                && close(actual.size.width, expected.size.width)
                && close(actual.size.height, expected.size.height),
            "conservative 4-corner AABB expected ≈{expected:?}, got {actual:?} \
             (the flipped composition would give ≈(1.2132, 28.2843, 14.1421, 14.1421))",
        );
    }

    #[test]
    fn with_properties_returns_none_for_singular_old_transform() {
        let primitives: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 10.0, 5.0)]);
        let ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let singular = LayerProperties {
            world_transform: crate::layout::Transform2D::scale(0.0, 0.0),
            ..LayerProperties::ROOT
        };
        let layer = Layer::picture_with_properties(
            ElementId::from_raw(1),
            Rect::from_xywh(0.0, 0.0, 10.0, 5.0),
            primitives,
            ids,
            crate::render::PropertyNodeRefs::ROOT,
            singular,
        );

        let new_properties = LayerProperties::ROOT;
        assert!(
            layer
                .with_properties(crate::render::PropertyNodeRefs::ROOT, new_properties)
                .is_none(),
            "a singular old world transform cannot be remapped",
        );
    }

    #[test]
    fn container_paint_bounds_unions_children() {
        let p1: Arc<[Primitive]> = Arc::from(vec![rect_primitive(0.0, 0.0, 10.0, 5.0)]);
        let i1: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let child1 = Layer::picture(
            ElementId::from_raw(1),
            Rect::from_xywh(0.0, 0.0, 10.0, 5.0),
            p1,
            i1,
        );
        let p2: Arc<[Primitive]> = Arc::from(vec![rect_primitive(20.0, 30.0, 5.0, 5.0)]);
        let i2: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(1)]);
        let child2 = Layer::picture(
            ElementId::from_raw(2),
            Rect::from_xywh(20.0, 30.0, 5.0, 5.0),
            p2,
            i2,
        );

        let container = Layer::container(ElementId::from_raw(99), vec![child1, child2]);

        assert_eq!(
            container.paint_bounds,
            Rect::from_xywh(0.0, 0.0, 25.0, 35.0)
        );
        match &container.content {
            LayerContent::Container { children } => assert_eq!(children.len(), 2),
            _ => panic!("expected Container"),
        }
    }

    #[test]
    fn container_with_no_children_has_zero_bounds() {
        let container = Layer::container(ElementId::from_raw(42), vec![]);
        assert_eq!(container.paint_bounds, Rect::ZERO);
    }

    #[test]
    fn effect_outsets_paint_bounds_by_effect_padding() {
        let p: Arc<[Primitive]> = Arc::from(vec![rect_primitive(10.0, 10.0, 20.0, 20.0)]);
        let i: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::root(0)]);
        let child = Layer::picture(
            ElementId::from_raw(7),
            Rect::from_xywh(10.0, 10.0, 20.0, 20.0),
            p,
            i,
        );
        let blur = GroupEffect::Blur(4.0);
        let padding = blur.padding();
        let layer = Layer::effect(ElementId::from_raw(8), blur, child);

        // Blur padding is the ceil of the effective radius; verify the
        // bounds were outset by exactly that amount on every edge.
        let expected =
            Rect::from_xywh(10.0, 10.0, 20.0, 20.0).outset(crate::layout::EdgeInsets::all(padding));
        assert_eq!(layer.paint_bounds, expected);
    }

    #[test]
    fn bump_stable_count_advances_until_saturation() {
        let layer = Layer::container(ElementId::from_raw(1), vec![]);
        assert_eq!(layer.raster_cache_state(), 0);
        layer.bump_stable_count();
        assert_eq!(layer.raster_cache_state(), 1);
        layer.bump_stable_count();
        assert_eq!(layer.raster_cache_state(), 2);
        // Saturate just below the Promoted sentinel.
        for _ in 0..u16::from(PROMOTED_SENTINEL) {
            layer.bump_stable_count();
        }
        assert_eq!(layer.raster_cache_state(), PROMOTED_SENTINEL - 1);
    }

    #[test]
    fn bump_stable_count_is_no_op_when_already_promoted() {
        let layer = Layer::container(ElementId::from_raw(1), vec![]);
        layer
            .raster_cache_state
            .store(PROMOTED_SENTINEL, std::sync::atomic::Ordering::Relaxed);
        layer.bump_stable_count();
        assert_eq!(layer.raster_cache_state(), PROMOTED_SENTINEL);
    }
}
