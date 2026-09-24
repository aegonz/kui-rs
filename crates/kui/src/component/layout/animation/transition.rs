//! Insertion/removal transition wrapper.

use crate::animation::{AnimatedField, AnimationChannel, Transaction, Transition, TransitionPhase};
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{AnyView, Element, EventHandler, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::render::RenderContext;

use super::{reconcile_child, transition_transaction};

/// Applies insertion transition effects to a view.
#[derive(Debug, Clone)]
pub struct TransitionView<Content> {
    content: Content,
    transition: Transition,
}

impl<Content: View> TransitionView<Content> {
    /// Create a transition wrapper.
    #[inline]
    pub fn new(content: Content, transition: Transition) -> Self {
        Self {
            content,
            transition,
        }
    }
}

impl<Content: View> View for TransitionView<Content> {
    type Element = TransitionElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let mut progress = AnimatedField::new(0.0);
        let tx = transition_transaction(ctx.transaction());
        progress.set_target(1.0, tx.effective_animation(AnimationChannel::Motion));

        TransitionElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: [Rect::ZERO],
            transition: self.transition.clone(),
            phase: TransitionPhase::Insertion,
            progress,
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
        let child_outcome = reconcile_child(
            &self.content,
            &mut element.child,
            element.child_bounds[0],
            &mut element.retained,
            ctx,
        );
        let transition_changed = element.transition != self.transition;
        element.transition = self.transition.clone();
        element.dirty.clear_rebuild();
        let own = if transition_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`TransitionView`].
pub struct TransitionElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: [Rect; 1],
    pub(super) transition: Transition,
    pub(super) phase: TransitionPhase,
    pub(super) progress: AnimatedField<f32>,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl TransitionElement {
    pub(super) fn start_removal(&mut self, transaction: Transaction) {
        self.phase = TransitionPhase::Removal;
        self.progress.set_target(0.0, None);
        let tx = transition_transaction(transaction);
        self.progress
            .set_target(1.0, tx.effective_animation(AnimationChannel::Motion));
    }

    pub(super) fn is_removal_complete(&self) -> bool {
        self.phase == TransitionPhase::Removal
            && !self.progress.is_animating()
            && self.progress.value() >= 1.0
    }
}

impl Element for TransitionElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the transition effect is render-only, so the
        // child is laid out under the same constraints (the owner caches it)
        // and the wrapper adopts the child's size, positioning it at origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let progress = self.progress.value();
        let effect = self.transition.effect(self.phase, progress, size);
        let start = ctx.primitive_count();
        // Blur is the outermost wrap so the transformed, opacity-adjusted
        // content is what gets blurred (matches user intent for combined
        // transitions like blur + scale).
        ctx.with_blur(effect.blur, |ctx| {
            ctx.with_transform(effect.transform, |ctx| {
                self.retained.render_untranslated(ctx, size);
                self.child.render_culled(ctx, size);
            });
        });
        ctx.multiply_opacity_from(start, effect.opacity);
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::TransitionView;
    use crate::animation::{
        AnimationClock, AnimationSpec, FakeAnimationClock, Spring, Transaction, Transition,
    };
    use crate::component::primitives::Empty;
    use crate::component::{BuildContext, View};
    use crate::environment::Environment;
    use crate::lifecycle::MountContext;
    use crate::scheduler::SchedulerBinding;

    #[tokio::test]
    async fn transition_spring_overshoots_scale() {
        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel(8);
        let scheduler = SchedulerBinding::new(clock, redraw_tx);
        let spring = Spring::new(1.0, 100.0, 5.0).expect("underdamped spring is valid");
        let environment = Environment::new();
        let mut build_ctx = BuildContext::new(&environment);
        build_ctx.set_transaction(Transaction::animated(AnimationSpec::spring(spring)));
        let mut element = TransitionView::new(Empty, Transition::scale(0.8)).build(&mut build_ctx);
        let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);

        scheduler.handle_begin_frame(t0);
        scheduler.handle_post_frame_callbacks();
        let overshot = (1..=90).any(|frame| {
            scheduler.handle_begin_frame(t0 + Duration::from_millis(frame * 16));
            scheduler.handle_post_frame_callbacks();
            element.progress.value() > 1.0
        });
        assert!(
            overshot,
            "transition wrapper must preserve spring progress above one"
        );
    }
}
