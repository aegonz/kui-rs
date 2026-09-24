//! [`DrawingGroup`] wrapper that flattens its subtree into an offscreen
//! scratch tagged with a structural content hash for renderer caching.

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

/// A wrapper that flattens its subtree into an offscreen scratch.
///
/// Tags the wrapped output with a structural content hash so the
/// renderer can serve byte-identical subtrees from a cached scratch
/// texture without re-rasterizing.
///
/// Mirrors SwiftUI `.drawingGroup()`. v1 falls back to the same render
/// path as [`CompositingGroup`](super::CompositingGroup) — the
/// `GroupEffect::DrawingGroup` variant carries the content hash so the
/// future GPU LRU cache can short-circuit re-rasterization without any
/// modifier-side changes.
#[derive(Debug, Clone)]
pub struct DrawingGroup<Content> {
    content: Content,
}

impl<Content: View> DrawingGroup<Content> {
    /// Wrap `content` in a drawing group.
    #[inline]
    pub const fn new(content: Content) -> Self {
        Self { content }
    }
}

impl<Content: View> View for DrawingGroup<Content> {
    type Element = DrawingGroupElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        DrawingGroupElement {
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

/// Element backing [`DrawingGroup`].
pub struct DrawingGroupElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for DrawingGroupElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child takes the full proposed box, and our
        // size is the child's size. Record the child at our local origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, size: Size) {
        ctx.with_drawing_group(|ctx| {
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

impl Lifecycle for DrawingGroupElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for DrawingGroupElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
