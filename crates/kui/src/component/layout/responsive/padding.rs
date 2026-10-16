//! [`ResponsivePadding`] responsive edge insets.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::lifecycle::ElementNode;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, EdgeInsets, Rect, Size, Transform2D};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::Responsive;

/// Padding resolved from a responsive value.
#[derive(Clone, Debug)]
pub struct ResponsivePadding<V> {
    child: V,
    padding: Responsive<EdgeInsets>,
}

impl<V> ResponsivePadding<V> {
    /// Create responsive padding.
    #[inline]
    pub const fn new(child: V, padding: Responsive<EdgeInsets>) -> Self {
        Self { child, padding }
    }
}

impl<V: View> View for ResponsivePadding<V> {
    type Element = ResponsivePaddingElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ResponsivePaddingElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            padding: self.padding.clone(),
            resolved_padding: EdgeInsets::ZERO,
            child_size: Size::ZERO,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let padding_changed = element.padding != self.padding;
        element.padding = self.padding.clone();
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if padding_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.child, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ResponsivePadding`].
pub struct ResponsivePaddingElement {
    id: ElementId,
    child: ElementNode,
    padding: Responsive<EdgeInsets>,
    resolved_padding: EdgeInsets,
    child_size: Size,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for ResponsivePaddingElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.resolved_padding = *self.padding.resolve(&ctx.style_context());
        // Single-pass: deflate the constraints by the padding, lay out the
        // child (owner caches it), record the child's LOCAL position at the
        // inset offset, then add the padding back (folded in from
        // layout_children).
        let child_constraints = constraints.deflate(self.resolved_padding);
        self.child_size = ctx.layout_child(&mut self.child, child_constraints, true);
        self.child_bounds = Rect::from_xywh(
            self.resolved_padding.left,
            self.resolved_padding.top,
            self.child_size.width,
            self.child_size.height,
        );
        constraints.constrain(self.child_size.expand(self.resolved_padding))
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        self.retained.render(ctx);
        ctx.push_transform(Transform2D::from_translation(self.child_bounds.origin));
        self.child.render_culled(ctx, self.child_bounds.size);
        ctx.pop_transform();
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

impl Lifecycle for ResponsivePaddingElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }
}

impl EventHandler for ResponsivePaddingElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let child_bounds = Rect::from_xywh(
            bounds.origin.x + self.child_bounds.origin.x,
            bounds.origin.y + self.child_bounds.origin.y,
            self.child_bounds.width(),
            self.child_bounds.height(),
        );
        self.child.on_event(event, ctx, child_bounds)
    }
}
