//! Spec-native `TweenAnimationBuilder<T>` view.
//!
//! Implicit single-target animation primitive: hand it a `target` value
//! and the framework allocates an internal [`AnimationController`] to
//! drive the tween from the previous value to the new `target` whenever
//! `target` changes between rebuilds. Its constructor accepts the target, one
//! complete authored [`AnimationSpec`], the policy [`AnimationChannel`], and
//! the builder closure. This preserves sequences, keyframes, repetition,
//! delays, and physics instead of collapsing motion to duration plus curve.
//!
//! Unlike [`AnimatedBuilder`][super::AnimatedBuilder] (which subscribes
//! to a caller-managed external animation), `TweenAnimationBuilder` is
//! self-contained — no controller plumbing on the caller's side.
//! Equivalent to KUI's existing `.animation(spec, value)` modifier,
//! exposed as a first-class view for situations where the modifier
//! shape doesn't fit (e.g. animating a value into a builder closure
//! that produces a different view structure than the modifier target).

use std::marker::PhantomData;
use std::sync::Arc;

use crate::animation::{
    Animatable, Animation, AnimationChannel, AnimationController, AnimationSpec, ListenerHandle,
    ResolvedAnimationSpec, Tween,
};
use crate::component::{AnyView, BuildContext, DirtyFlags, Element, ElementNode, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Re-runs `build` against a tweened value that animates between the
/// most recent `target` and the new `target` whenever `target` changes.
///
/// `T: Animatable + PartialEq` provides canonical typed interpolation and
/// makes a stable target a no-op rather than re-arming the controller.
pub struct TweenAnimationBuilder<T, B, V>
where
    T: Animatable + PartialEq,
    B: Fn(T) -> V + Send + Sync + 'static,
    V: View,
{
    target: T,
    animation: AnimationSpec,
    channel: AnimationChannel,
    build: B,
    _view: PhantomData<fn() -> V>,
}

impl<T, B, V> TweenAnimationBuilder<T, B, V>
where
    T: Animatable + PartialEq,
    B: Fn(T) -> V + Send + Sync + 'static,
    V: View,
{
    /// Build a `TweenAnimationBuilder` that animates toward `target` with the
    /// complete authored `animation`. `channel` makes accessibility policy
    /// resolution explicit for the value's visual role.
    #[inline]
    pub fn new(target: T, animation: AnimationSpec, channel: AnimationChannel, build: B) -> Self {
        Self {
            target,
            animation,
            channel,
            build,
            _view: PhantomData,
        }
    }
}

impl<T, B, V> View for TweenAnimationBuilder<T, B, V>
where
    T: Animatable + PartialEq,
    B: Fn(T) -> V + Send + Sync + 'static,
    V: View,
{
    type Element = TweenAnimationBuilderElement<T>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let view = (self.build)(self.target.clone());
        let child = view.build_any(ctx);
        TweenAnimationBuilderElement {
            id: ElementId::new(),
            target: self.target.clone(),
            animation_spec: self.animation.clone(),
            channel: self.channel,
            resolved_animation: self.animation.resolve(ctx.animation_policy(), self.channel),
            tween: Arc::new(Tween::new(self.target.clone(), self.target.clone())),
            controller: None,
            animation: None,
            _subscription: None,
            children: vec![child],
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): tween retargets are
    /// content-level; the rebuilt child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        let mut changed = false;
        let resolved_animation = self.animation.resolve(ctx.animation_policy(), self.channel);
        let target_changed = element.target != self.target;
        let resolved_animation_changed = element.resolved_animation != resolved_animation;
        let active_spec_changed = element
            .controller
            .as_ref()
            .is_some_and(AnimationController::is_animating)
            && resolved_animation_changed;
        // If the target changed between rebuilds, retarget the tween
        // and animate from current → new target. An active run also restarts
        // from its sampled value when the resolved spec changes, even if its
        // target is stable, so policy changes can snap immediately and timing
        // changes never leave a stale simulation in flight.
        if target_changed || active_spec_changed {
            let current = element
                .animation
                .as_ref()
                .map_or_else(|| element.target.clone(), |a| a.value());
            element.tween.retarget(current, self.target.clone());
            element.target = self.target.clone();
            if let Some(controller) = &element.controller {
                match resolved_animation.clone() {
                    Some(animation) => {
                        controller.set_value(0.0);
                        controller.animate_to(1.0, animation);
                    }
                    None => {
                        element
                            .tween
                            .retarget(self.target.clone(), self.target.clone());
                        controller.set_value(1.0);
                    }
                }
            } else {
                element
                    .tween
                    .retarget(self.target.clone(), self.target.clone());
            }
            changed = true;
        }
        let authored_spec_changed = element.animation_spec != self.animation;
        let channel_changed = element.channel != self.channel;
        if authored_spec_changed || channel_changed {
            element.animation_spec = self.animation.clone();
            element.channel = self.channel;
            changed = true;
        }
        element.resolved_animation = resolved_animation;

        // Re-run the builder against the latest tweened value.
        let value = element
            .animation
            .as_ref()
            .map_or_else(|| element.target.clone(), |a| a.value());
        let view = (self.build)(value);
        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&view, element.children[0].as_mut(), ctx);
        let child_outcome = if matched {
            child_outcome
        } else {
            element.children[0] = view.build_any(ctx);
            crate::component::RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        let own = if changed {
            crate::component::RebuildOutcome::ContentChanged
        } else {
            crate::component::RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`TweenAnimationBuilder`].
pub struct TweenAnimationBuilderElement<T>
where
    T: Animatable + PartialEq,
{
    id: ElementId,
    target: T,
    animation_spec: AnimationSpec,
    channel: AnimationChannel,
    resolved_animation: Option<ResolvedAnimationSpec>,
    tween: Arc<Tween<T>>,
    controller: Option<AnimationController>,
    animation: Option<Arc<dyn Animation<T>>>,
    _subscription: Option<ListenerHandle>,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

impl<T> Lifecycle for TweenAnimationBuilderElement<T>
where
    T: Animatable + PartialEq,
{
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let scheduler = Arc::clone(ctx.scheduler());
        let controller = AnimationController::with_options(&scheduler, 0.0, 1.0, true);
        let animation: Arc<dyn Animation<T>> =
            Arc::clone(&self.tween).animate(controller.animation());
        self._subscription = ctx.observe_animation(&animation);
        self.controller = Some(controller);
        self.animation = Some(animation);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        if let Some(c) = self.controller.take() {
            c.stop();
        }
        self.animation = None;
        self._subscription = None;
    }
}

impl<T> Element for TweenAnimationBuilderElement<T>
where
    T: Animatable + PartialEq,
{
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(
            &mut self.children[0],
            constraints,
            /* parent_uses_size */ true,
        );
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.children[0].render(ctx, size);
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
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

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::TweenAnimationBuilder;
    use crate::animation::{
        AnimationChannel, AnimationClock, AnimationController, AnimationPolicy, AnimationSpec,
        FakeAnimationClock,
    };
    use crate::component::primitives::Empty;
    use crate::component::{BuildContext, Lifecycle, View};
    use crate::environment::Environment;
    use crate::lifecycle::MountContext;
    use crate::scheduler::SchedulerBinding;

    fn empty(_: f32) -> Empty {
        Empty
    }

    fn scheduler() -> (Arc<SchedulerBinding>, Instant) {
        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel(8);
        (SchedulerBinding::new(clock, redraw_tx), t0)
    }

    fn pump(scheduler: &Arc<SchedulerBinding>, now: Instant) {
        scheduler.handle_begin_frame(now);
        scheduler.handle_post_frame_callbacks();
    }

    #[test]
    fn tween_animation_builder_requires_channel_and_honors_policy() {
        let builder = TweenAnimationBuilder::new(
            1.0_f32,
            AnimationSpec::linear(Duration::from_millis(100)),
            AnimationChannel::Motion,
            empty,
        );

        assert_eq!(builder.channel, AnimationChannel::Motion);
        assert!(
            builder
                .animation
                .resolve(AnimationPolicy::ReducedMotion, builder.channel)
                .is_none(),
            "reduced-motion policy must snap a motion-channel builder"
        );
    }

    #[tokio::test]
    async fn active_same_target_spec_change_restarts_from_sampled_value() {
        let environment = Environment::new();
        let mut build_ctx = BuildContext::new(&environment);
        let original = AnimationSpec::linear(Duration::from_millis(100));
        let mut element =
            TweenAnimationBuilder::new(0.0_f32, original.clone(), AnimationChannel::Motion, empty)
                .build(&mut build_ctx);
        let (scheduler, t0) = scheduler();
        let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        element.on_mount(&mut mount_ctx);

        TweenAnimationBuilder::new(1.0_f32, original, AnimationChannel::Motion, empty)
            .rebuild(&mut element, &mut build_ctx);
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(25));
        let sampled = element
            .animation
            .as_ref()
            .expect("mounted animation")
            .value();
        assert!(sampled > 0.0 && sampled < 1.0);

        let delayed = AnimationSpec::linear(Duration::from_millis(100))
            .delay(Duration::from_millis(75))
            .expect("short delay is valid");
        TweenAnimationBuilder::new(1.0_f32, delayed, AnimationChannel::Motion, empty)
            .rebuild(&mut element, &mut build_ctx);
        pump(&scheduler, t0 + Duration::from_millis(25));
        pump(&scheduler, t0 + Duration::from_millis(75));
        let held = element
            .animation
            .as_ref()
            .expect("mounted animation")
            .value();
        assert!(
            (held - sampled).abs() <= f32::EPSILON,
            "same-target spec change must restart from sampled {sampled}, got {held}"
        );
    }

    #[tokio::test]
    async fn active_same_target_policy_change_snaps_motion() {
        let environment = Environment::new();
        let mut build_ctx = BuildContext::new(&environment);
        let animation = AnimationSpec::linear(Duration::from_millis(100));
        let mut element =
            TweenAnimationBuilder::new(0.0_f32, animation.clone(), AnimationChannel::Motion, empty)
                .build(&mut build_ctx);
        let (scheduler, t0) = scheduler();
        let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        element.on_mount(&mut mount_ctx);
        TweenAnimationBuilder::new(1.0_f32, animation.clone(), AnimationChannel::Motion, empty)
            .rebuild(&mut element, &mut build_ctx);
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(25));
        assert!(
            element
                .controller
                .as_ref()
                .is_some_and(AnimationController::is_animating)
        );

        let mut reduced_environment = Environment::new();
        reduced_environment.insert(AnimationPolicy::ReducedMotion);
        let mut reduced_ctx = BuildContext::new(&reduced_environment);
        TweenAnimationBuilder::new(1.0_f32, animation, AnimationChannel::Motion, empty)
            .rebuild(&mut element, &mut reduced_ctx);

        assert!(
            !element
                .controller
                .as_ref()
                .is_some_and(AnimationController::is_animating)
        );
        assert_eq!(
            element
                .animation
                .as_ref()
                .expect("mounted animation")
                .value(),
            1.0
        );
    }
}
