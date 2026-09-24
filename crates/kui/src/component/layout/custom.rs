//! View adapter that drives a user-defined [`Layout`] implementation.
//!
//! Pair any [`Layout`] with a tuple of children to obtain a regular [`View`]
//! whose layout pass delegates to the user algorithm.
//!
//! ```ignore
//! use kui::layout::{Layout, BoxConstraints, Subviews, Size, Rect, Point};
//! use kui::component::layout::CustomLayout;
//!
//! struct Row;
//! impl Layout for Row {
//!     type Cache = ();
//!     fn size_that_fits(&self, c: BoxConstraints, sv: &mut Subviews<'_, '_>, _: &mut ()) -> Size {
//!         let mut w = 0.0_f32;
//!         let mut h = 0.0_f32;
//!         for i in 0..sv.len() {
//!             let s = sv.size_that_fits(i, BoxConstraints::unbounded());
//!             w += s.width;
//!             h = h.max(s.height);
//!         }
//!         c.constrain(Size::new(w, h))
//!     }
//!     fn place_subviews(&self, b: Rect, _: BoxConstraints, sv: &mut Subviews<'_, '_>, _: &mut ()) {
//!         let mut x = b.origin.x;
//!         for i in 0..sv.len() {
//!             let s = sv.size_that_fits(i, BoxConstraints::unbounded());
//!             sv.place(i, Point::new(x, b.origin.y), BoxConstraints::unbounded());
//!             x += s.width;
//!         }
//!     }
//! }
//!
//! let _ = CustomLayout::new(Row, (text_a, text_b));
//! ```

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, View,
};
use crate::component::view_tuple::ViewTuple;
use crate::interaction::ElementId;
use crate::layout::protocol::{Layout, SubviewPlacement, Subviews};
use crate::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use crate::render::RenderContext;

/// View that delegates layout to a user-defined [`Layout`] algorithm.
///
/// `L` is the layout algorithm; `C` is any [`ViewTuple`] of children. The
/// children are built at first reconcile and reused thereafter.
#[derive(Debug, Clone)]
pub struct CustomLayout<L, C> {
    layout: L,
    children: C,
}

impl<L, C> CustomLayout<L, C>
where
    L: Layout,
    C: ViewTuple,
{
    /// Create a new custom layout view.
    #[inline]
    pub fn new(layout: L, children: C) -> Self {
        Self { layout, children }
    }
}

impl<L, C> View for CustomLayout<L, C>
where
    L: Layout + Clone,
    C: ViewTuple,
{
    type Element = CustomLayoutElement<L>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let children = self.children.build_all(ctx);
        let count = children.len();
        CustomLayoutElement {
            id: ElementId::new(),
            layout: self.layout.clone(),
            cache: L::Cache::default(),
            children,
            placements: vec![SubviewPlacement { bounds: Rect::ZERO }; count],
            child_bounds: vec![Rect::ZERO; count],
            cached_constraints: None,
            cached_size: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Container delegation (audit G1 step 3): same lift as the stacks —
    /// own replace/reorder escalates, otherwise the merged child outcome
    /// decides.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let result = self.children.rebuild_all(&mut element.children, ctx);
        let mut outcome = if result.any_replaced || result.reordered {
            RebuildOutcome::StructureChanged
        } else {
            result.outcome
        };

        // Always update the algorithm in case the user passes a new
        // configured instance; the cache is preserved.
        element.layout = self.layout.clone();

        let count = element.children.len();
        if element.placements.len() != count {
            element
                .placements
                .resize(count, SubviewPlacement { bounds: Rect::ZERO });
            element.child_bounds.resize(count, Rect::ZERO);
            outcome = RebuildOutcome::StructureChanged;
        }

        element.dirty.clear_rebuild();
        if outcome.any_change() {
            element.dirty.mark_layout();
            element.cached_constraints = None;
            element.cached_size = None;
        }
        outcome
    }
}

/// Element backing for [`CustomLayout`].
pub struct CustomLayoutElement<L: Layout> {
    id: ElementId,
    layout: L,
    cache: L::Cache,
    children: Vec<ElementNode>,
    placements: Vec<SubviewPlacement>,
    child_bounds: Vec<Rect>,
    cached_constraints: Option<BoxConstraints>,
    cached_size: Option<Size>,
    dirty: DirtyFlags,
}

impl<L: Layout> Element for CustomLayoutElement<L> {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: measure via the user algorithm's `size_that_fits`, then
        // place children within the resolved bounds in the same pass (the old
        // `layout_children` arrange step is folded in here). The owner caches
        // each child by id + constraints inside `Subviews`, so the per-element
        // self-cache (cached_constraints/cached_size) is dead — green-up removes
        // it. The user `Layout` trait now speaks `BoxConstraints` directly, so
        // the incoming constraints flow through both phases unchanged.
        let count = self.children.len();
        if self.placements.len() != count {
            self.placements
                .resize(count, SubviewPlacement { bounds: Rect::ZERO });
        }
        if self.child_bounds.len() != count {
            self.child_bounds.resize(count, Rect::ZERO);
        }

        // Measure phase: ask the user algorithm for our size.
        let measured = {
            let mut subviews = Subviews::measuring(&mut self.children, ctx);
            self.layout
                .size_that_fits(constraints, &mut subviews, &mut self.cache)
        };
        let size = constraints.constrain(measured);

        // Arrange phase: place children within the resolved bounds. Reset
        // placements first so missed `place()` calls surface as zero rects
        // rather than stale ones.
        for slot in &mut self.placements {
            slot.bounds = Rect::ZERO;
        }
        let bounds = Rect::new(Point::ZERO, size);
        let place_constraints = BoxConstraints::tight(size);
        {
            let mut subviews = Subviews::placing(&mut self.children, ctx, &mut self.placements);
            self.layout
                .place_subviews(bounds, place_constraints, &mut subviews, &mut self.cache);
        }
        for (slot, target) in self.placements.iter().zip(self.child_bounds.iter_mut()) {
            *target = slot.bounds;
        }

        size
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        for (child, child_bounds) in self.children.iter().zip(self.child_bounds.iter()) {
            let transform = Transform2D::translate(child_bounds.origin.x, child_bounds.origin.y);
            ctx.with_transform(transform, |ctx| {
                child.as_element().render(ctx, child_bounds.size);
            });
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        if let Some(slot) = self.child_bounds.get_mut(index) {
            *slot = bounds;
        }
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl<L: Layout> EventHandler for CustomLayoutElement<L> {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        // CustomLayout itself has no interactive behavior; routing happens
        // through the framework's hit-testing of cached child bounds.
        let _ = event;
        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;
    use crate::layout::{BoxConstraints, LayoutOwner, Point, Rect, Size};

    #[derive(Clone)]
    struct FixedSize(Size);

    /// Element for FixedSize used to verify size_that_fits/place_subviews
    /// receive concrete child measurements.
    struct FixedSizeElement {
        size: Size,
        dirty: DirtyFlags,
        id: ElementId,
    }

    impl View for FixedSize {
        type Element = FixedSizeElement;
        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            FixedSizeElement {
                size: self.0,
                dirty: DirtyFlags::needs_rebuild(),
                id: ElementId::new(),
            }
        }
        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let changed = element.size != self.0;
            element.size = self.0;
            element.dirty.clear_rebuild();
            changed
        }
    }

    impl Element for FixedSizeElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            // layout-v2: `constraints.constrain(size)` is the single-pass
            // equivalent of the old `proposal.clamp_intrinsic(size)` — exact
            // axes pin to the value, loose axes clamp to max, unbounded axes
            // return the intrinsic.
            constraints.constrain(self.size)
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }
        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }
        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[derive(Clone)]
    struct Row;

    impl Layout for Row {
        type Cache = ();

        fn size_that_fits(
            &self,
            constraints: BoxConstraints,
            subviews: &mut Subviews<'_, '_>,
            _cache: &mut (),
        ) -> Size {
            let mut width = 0.0_f32;
            let mut height = 0.0_f32;
            for i in 0..subviews.len() {
                let s = subviews.size_that_fits(i, BoxConstraints::unbounded());
                width += s.width;
                height = height.max(s.height);
            }
            constraints.constrain(Size::new(width, height))
        }

        fn place_subviews(
            &self,
            bounds: Rect,
            _constraints: BoxConstraints,
            subviews: &mut Subviews<'_, '_>,
            _cache: &mut (),
        ) {
            let mut x = bounds.origin.x;
            for i in 0..subviews.len() {
                let constraints = BoxConstraints::loose(bounds.size);
                let s = subviews.size_that_fits(i, constraints);
                subviews.place(i, Point::new(x, bounds.origin.y), constraints);
                x += s.width;
            }
        }
    }

    #[test]
    fn custom_layout_size_aggregates_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = CustomLayout::new(
            Row,
            (
                FixedSize(Size::new(20.0, 10.0)),
                FixedSize(Size::new(30.0, 15.0)),
            ),
        );
        let mut element = view.build(&mut build_ctx);

        let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
        assert_eq!(size, Size::new(50.0, 15.0));
    }

    #[test]
    fn custom_layout_places_children_horizontally() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = CustomLayout::new(
            Row,
            (
                FixedSize(Size::new(20.0, 10.0)),
                FixedSize(Size::new(30.0, 15.0)),
            ),
        );
        let mut element = view.build(&mut build_ctx);

        // layout-v2: single-pass layout measures and places children in one
        // pass — there is no separate layout_children step. Children are
        // positioned within the resolved size (50x15 here).
        let _ = element.layout(
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        let bounds = element.cached_child_bounds();
        assert_eq!(bounds.len(), 2);
        assert_eq!(bounds[0], Rect::from_xywh(0.0, 0.0, 20.0, 10.0));
        assert_eq!(bounds[1], Rect::from_xywh(20.0, 0.0, 30.0, 15.0));
    }

    #[test]
    fn custom_layout_caches_size_for_repeat_proposal() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = CustomLayout::new(Row, (FixedSize(Size::new(10.0, 10.0)),));
        let mut element = view.build(&mut build_ctx);

        // layout-v2: the per-element self-cache is gone (the owner caches each
        // child by id + constraints). Two layouts under identical constraints
        // must still return the same size — single-pass layout is deterministic.
        let constraints = BoxConstraints::unbounded();
        let first = element.layout(constraints, &mut layout_ctx);
        let second = element.layout(constraints, &mut layout_ctx);
        assert_eq!(first, second);
    }

    #[test]
    fn custom_layout_with_no_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view: CustomLayout<Row, ()> = CustomLayout::new(Row, ());
        let mut element = view.build(&mut build_ctx);

        let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
        assert_eq!(size, Size::ZERO);
        assert!(element.cached_child_bounds().is_empty());
    }

    #[test]
    fn custom_layout_renders_children_with_translation() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Empty has no rendered output but the call path must not panic.
        // layout-v2: single-pass layout positions children; no separate
        // layout_children step.
        let view = CustomLayout::new(Row, (Empty, Empty));
        let mut element = view.build(&mut build_ctx);
        let _ = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

        let mut render_ctx = RenderContext::new();
        Element::render(&element, &mut render_ctx, Size::new(10.0, 10.0));
        // Rendering empty children should not produce primitives.
        assert!(render_ctx.primitives().is_empty());
    }
}
