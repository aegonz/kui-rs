//! Static [`Opacity`] wrapper and its element.

use super::reconcile_child;
use crate::animation::{AnimatedField, AnimationChannel};
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::render::RenderContext;

/// A static opacity wrapper.
#[derive(Debug, Clone)]
pub struct Opacity<Content> {
    content: Content,
    opacity: f32,
}

impl<Content: View> Opacity<Content> {
    /// Create an opacity wrapper.
    #[inline]
    pub fn new(content: Content, opacity: f32) -> Self {
        Self { content, opacity }
    }
}

impl<Content: View> View for Opacity<Content> {
    type Element = OpacityElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        OpacityElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            opacity: AnimatedField::new(self.opacity),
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
        let opacity_changed = element.opacity.set_target_with_context(
            self.opacity,
            ctx.transaction_ref()
                .effective_animation(AnimationChannel::Opacity),
            ctx,
            element.id,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        element.dirty.clear_rebuild();
        let own = if opacity_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(reconcile_child(
            &self.content,
            &mut element.child,
            element.child_bounds[0],
            &mut element.retained,
            ctx,
        ))
    }
}

/// Element backing [`Opacity`].
pub struct OpacityElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) opacity: AnimatedField<f32>,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for OpacityElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: lay the child out under the same constraints and
        // adopt its size. The child fills this element at the local origin.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let start = ctx.primitive_count();
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
        ctx.multiply_opacity_from(start, self.opacity.value());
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

impl Lifecycle for OpacityElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.opacity.attach_if_pending(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.opacity.detach();
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for OpacityElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
