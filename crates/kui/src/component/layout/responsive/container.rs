//! [`ResponsiveContainer`] view + element.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::lifecycle::ElementNode;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Establishes a responsive query container for descendants.
#[derive(Clone, Debug)]
pub struct ResponsiveContainer<V> {
    child: V,
}

impl<V> ResponsiveContainer<V> {
    /// Create a responsive query container.
    #[inline]
    pub const fn new(child: V) -> Self {
        Self { child }
    }
}

impl<V: View> View for ResponsiveContainer<V> {
    type Element = ResponsiveContainerElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ResponsiveContainerElement::new(self.child.build_any(ctx))
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): pure pass-through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        element.rebuild_child(&self.child, ctx)
    }
}

/// Element backing [`ResponsiveContainer`].
pub struct ResponsiveContainerElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl ResponsiveContainerElement {
    fn new(child: ElementNode) -> Self {
        Self {
            id: ElementId::new(),
            child,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild_child<V: View>(
        &mut self,
        child: &V,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        let outcome = Reconciler::reconcile_child_outcome(
            child,
            &mut self.child,
            self.child_bounds,
            &mut self.retained,
            ctx,
        );
        if outcome.any_change() {
            self.dirty.mark_layout();
        }
        self.dirty.clear_rebuild();
        outcome
    }
}

impl Element for ResponsiveContainerElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // layout-v2: a `ResponsiveContainer` is a transparent boundary — its
        // child (a `ResponsiveFrame`, a `ResponsivePadding`, ...) resolves its own
        // size against the container metrics. Propose LOOSE constraints
        // (min 0, same max) so a child that resolves to e.g. a 50%-of-400 = 200
        // width keeps that 200; passing the incoming (tight) constraint straight
        // through would stretch the child to the full container box. The
        // container then hugs the child via `constrain`.
        let child_constraints = BoxConstraints::loose(constraints.max);
        let child_size = ctx.layout_child(&mut self.child, child_constraints, true);
        let own = constraints.constrain(child_size);
        // Record the CHILD's resolved size (not the container's own size).
        // Under a tight outer constraint the container's own size is forced up
        // (e.g. to 400), but the child may have resolved smaller (e.g. a 50%
        // responsive frame = 200) and stays at its size, anchored at the
        // origin. Recording `own` here would mask that and report the child as
        // full-width.
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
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
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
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

impl Lifecycle for ResponsiveContainerElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }
}

impl EventHandler for ResponsiveContainerElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
