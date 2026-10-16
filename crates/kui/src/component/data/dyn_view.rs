//! Dynamic view wrapper for `Box<dyn AnyView>`.
//!
//! This module provides [`DynView`], a wrapper that allows `Box<dyn AnyView>`
//! to be used anywhere a concrete `View` type is required.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::data::DynView;
//! use kui::component::layout::Frame;
//!
//! // Some factory returns Box<dyn AnyView>
//! let view: Box<dyn AnyView> = factory.create();
//!
//! // Wrap it to use anywhere a concrete View is required
//! Frame::new(DynView::new(view)).size(200.0, 100.0)
//! ```

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, FlexItemStyle, Flexibility, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::StyleContext;

/// A wrapper that makes `Box<dyn AnyView>` usable as a concrete `View` type.
///
/// This is useful when you have a dynamically-typed view (e.g., from a widget
/// registry) but need to use it in a context that requires `V: View`.
pub struct DynView {
    inner: Box<dyn AnyView>,
}

impl DynView {
    /// Create a new DynView wrapping the given AnyView.
    pub fn new(view: Box<dyn AnyView>) -> Self {
        Self { inner: view }
    }
}

impl View for DynView {
    type Element = DynViewElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        // `ElementId::new()` transparently adopts the id the framework's
        // `<V as AnyView>::build_any` trampoline pre-allocated for us
        // (via the `PENDING_BUILD_ID` thread-local) when we're being
        // built that way. Outside the trampoline (direct inherent-method
        // tests, etc.) it falls through to a fresh atomic id.
        DynViewElement {
            id: ElementId::new(),
            inner: vec![self.inner.build_any(ctx)],
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the boxed view's outcome
    /// passes through; a type switch replaces the element (structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        let (child_outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
            self.inner.as_ref(),
            element.inner[0].as_mut(),
            ctx,
        );

        if !type_matched {
            // Type changed - rebuild entirely
            let old = std::mem::replace(
                &mut element.inner[0],
                Reconciler::build_settled(self.inner.as_ref(), ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            element.dirty.mark_rebuild();
            crate::component::RebuildOutcome::StructureChanged
        } else {
            element.dirty.clear_rebuild();
            child_outcome
        }
    }
}

/// Element backing for [`DynView`].
pub struct DynViewElement {
    /// Stable id so dependencies read by a wrapped [`Reactive`](super::Reactive)
    /// scope target a real retained element. Without an id, dependency
    /// ownership would be missing while the wrapped view builds, leaving
    /// reactive writes unable to dirty the chart/widget subtree.
    id: ElementId,
    /// Stored as Vec for slice-based children() API (always has exactly 1 element)
    inner: Vec<ElementNode>,
    /// Cached LOCAL bounds (child fills container at 0,0)
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for DynViewElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: lay out the wrapped child (the owner caches it) and
        // adopt its size 1:1. The child fills this transparent wrapper, so
        // its LOCAL bounds sit at origin with the measured size.
        let size = ctx.layout_child(&mut self.inner[0], constraints, true);
        self.child_bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Child renders at local origin - no transform needed (already at 0,0)
        self.retained.render_untranslated(ctx, size);
        self.inner[0].render(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.inner
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.inner
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    // Transparent wrapper: layout traits come from the wrapped element, so
    // a Spacer stays expandable and a TextView stays shrinkable inside a
    // stack even when boxed through `DynView`.

    fn flexibility(&self) -> Flexibility {
        self.inner[0].flexibility()
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        self.inner[0].wants_fill(axis)
    }

    fn min_main_size(&self, axis: Axis) -> Option<f32> {
        self.inner[0].min_main_size(axis)
    }

    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        self.inner[0].flex_item_style(ctx)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Lifecycle for DynViewElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for DynViewElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Pass ABSOLUTE bounds to child (child fills entire container)
        self.inner[0].on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::RectView;
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;

    #[test]
    fn test_dyn_view_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let inner: Box<dyn AnyView> = Box::new(RectView::new());
        let dyn_view = DynView::new(inner);

        let _element = dyn_view.build(&mut ctx);
    }

    #[test]
    fn test_dyn_view_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let inner: Box<dyn AnyView> = Box::new(RectView::new().size(100.0, 50.0));
        let dyn_view = DynView::new(inner);

        let mut element = dyn_view.build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 50.0);
    }

    #[test]
    fn dyn_view_element_has_stable_id_for_reactive_dependency_ownership() {
        // Without an id, dependencies read by a wrapped Reactive scope cannot
        // attach to a retained owner. That made revision-counter patterns
        // appear to work on the initial click but drop subsequent updates.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let inner: Box<dyn AnyView> = Box::new(RectView::new());
        let element = DynView::new(inner).build(&mut ctx);
        let _ = element.element_id();
    }

    #[test]
    fn dyn_view_forwards_layout_traits_of_wrapped_view() {
        use crate::component::layout::Spacer;
        use crate::layout::{Axis, Flexibility};

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let inner: Box<dyn AnyView> = Box::new(Spacer::new());
        let element = DynView::new(inner).build(&mut ctx);

        // DynView is a transparent wrapper: a Spacer keeps behaving like a
        // Spacer inside a stack even when boxed through DynView.
        assert_eq!(Element::flexibility(&element), Flexibility::Expandable);
        assert!(Element::wants_fill(&element, Axis::Horizontal));
        assert!(Element::wants_fill(&element, Axis::Vertical));
    }

    #[test]
    fn test_dyn_view_with_frame() {
        use crate::component::layout::Frame;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let inner: Box<dyn AnyView> = Box::new(RectView::new());
        let framed = Frame::new(DynView::new(inner)).size(200.0, 100.0);

        let _element = framed.build(&mut ctx);
    }
}
