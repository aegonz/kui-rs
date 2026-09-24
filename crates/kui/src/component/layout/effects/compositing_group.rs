//! [`CompositingGroup`] wrapper that flattens its subtree to a scratch
//! before compositing into the parent pass.

use super::reconcile_child;
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;

/// A wrapper that flattens its subtree into an offscreen scratch texture
/// before compositing back into the main pass. Mirrors SwiftUI
/// `.compositingGroup()`.
///
/// Useful when an outer modifier (e.g. `.opacity(0.5)`) should apply to
/// the composed image rather than to each child independently. Without a
/// compositing group, overlapping children blend their alphas with the
/// background separately, producing visible double-blending at overlaps.
#[derive(Debug, Clone)]
pub struct CompositingGroup<Content> {
    content: Content,
}

impl<Content: View> CompositingGroup<Content> {
    /// Wrap `content` in a compositing group.
    #[inline]
    pub const fn new(content: Content) -> Self {
        Self { content }
    }
}

impl<Content: View> View for CompositingGroup<Content> {
    type Element = CompositingGroupElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        CompositingGroupElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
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
        element.dirty.clear_rebuild();
        reconcile_child(
            &self.content,
            &mut element.child,
            element.child_bounds[0],
            &mut element.retained,
            ctx,
        )
    }
}

/// Element backing [`CompositingGroup`].
pub struct CompositingGroupElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for CompositingGroupElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child takes the full proposed box, and our
        // size is the child's size. Record the child at our local origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, size: Size) {
        ctx.with_compositing_group(|ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render(ctx, size);
        });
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
        &self.child_bounds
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

impl Lifecycle for CompositingGroupElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for CompositingGroupElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
