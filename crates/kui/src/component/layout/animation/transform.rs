//! Animatable transform wrapper.

use crate::animation::{AnimatedField, AnimationChannel};
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{AnyView, Element, EventHandler, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use crate::render::RenderContext;

use super::reconcile_child;

/// Static/animatable transform wrapper.
#[derive(Debug, Clone)]
pub struct TransformEffect<Content> {
    content: Content,
    offset: Point,
    scale: f32,
    rotation: f32,
}

impl<Content: View> TransformEffect<Content> {
    /// Create a transform wrapper.
    #[inline]
    pub const fn new(content: Content, offset: Point, scale: f32, rotation: f32) -> Self {
        Self {
            content,
            offset,
            scale,
            rotation,
        }
    }
}

impl<Content: View> View for TransformEffect<Content> {
    type Element = TransformEffectElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        TransformEffectElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: [Rect::ZERO],
            offset: AnimatedField::new(self.offset),
            scale: AnimatedField::new(self.scale),
            rotation: AnimatedField::new(self.rotation),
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
        let tx = ctx.transaction();
        let child_outcome = reconcile_child(
            &self.content,
            &mut element.child,
            element.child_bounds[0],
            &mut element.retained,
            ctx,
        );
        let motion = tx.effective_animation(AnimationChannel::Motion);
        let mut own_changed = element.offset.set_target_with_context(
            self.offset,
            motion.clone(),
            ctx,
            element.id,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        own_changed |= element.scale.set_target_with_context(
            self.scale,
            motion.clone(),
            ctx,
            element.id,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        own_changed |= element.rotation.set_target_with_context(
            self.rotation,
            motion,
            ctx,
            element.id,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        element.dirty.clear_rebuild();
        let own = if own_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`TransformEffect`].
pub struct TransformEffectElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: [Rect; 1],
    pub(super) offset: AnimatedField<Point>,
    pub(super) scale: AnimatedField<f32>,
    pub(super) rotation: AnimatedField<f32>,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for TransformEffectElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child is laid out under the same
        // constraints (the owner caches it). The transform is render-only,
        // so the wrapper takes the child's size and positions the child at
        // the local origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let offset = self.offset.value();
        let scale = self.scale.value();
        let rotation = self.rotation.value();
        let center = Point::new(size.width * 0.5, size.height * 0.5);
        let transform = Transform2D::from_translation(offset)
            .then(&Transform2D::translate(center.x, center.y))
            .then(&Transform2D::scale_uniform(scale))
            .then(&Transform2D::rotate(rotation))
            .then(&Transform2D::translate(-center.x, -center.y));

        ctx.with_transform(transform, |ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render_culled(ctx, size);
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
