//! Push-based animated field for element-owned values.
//!
//! Wraps the standard
//! [`AnimationController`] + [`Tween<T>`] + [`Animation<T>`] +
//! [`ListenerHandle`] quartet behind a small `set_target` API so consumers
//! do not each re-declare controller, tween, animation, and subscription
//! state.
//!
//! Before [`Self::attach`], reads fall back to the tween's endpoints
//! (`target() == value() == tween.end()`) and [`Self::set_target`]
//! records the complete resolved specification for replay on attach. That
//! keeps unmounted unit tests working without collapsing authored semantics.

use std::fmt;
use std::sync::Arc;

use super::{
    Animatable, Animation, AnimationController, AnimationExt, ListenerHandle,
    ResolvedAnimationSpec, Tween,
};
use crate::component::DirtyKind;
use crate::interaction::ElementId;
use crate::lifecycle::MountContext;
use crate::reactive::DirtyRegistry;
use crate::scheduler::SchedulerBinding;

/// How controller ticks invalidate the owning element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnimationInvalidation {
    /// Render-only value: skip rebuild and layout.
    Paint,
    /// Geometry-affecting value: run the conservative rebuild/layout path.
    Layout,
}

impl AnimationInvalidation {
    #[inline]
    const fn schedules_layout(self) -> bool {
        matches!(self, Self::Layout)
    }

    #[inline]
    const fn dirty_kind(self) -> DirtyKind {
        match self {
            Self::Paint => DirtyKind::Paint,
            Self::Layout => DirtyKind::Rebuild,
        }
    }
}

/// Push-based animator over `T: Animatable + PartialEq`.
///
/// `Debug` is implemented to print only the target — the controller
/// and listener-handle internals are not interesting at the
/// element-debug level, and they're not `Debug` themselves anyway.
pub(crate) struct AnimatedField<T: Animatable + PartialEq> {
    tween: Arc<Tween<T>>,
    target: T,
    last_animation: Option<ResolvedAnimationSpec>,
    pending_replay: bool,
    controller: Option<AnimationController>,
    animation: Option<Arc<dyn Animation<T>>>,
    /// Dropping the handle unregisters the value-change listener that
    /// marks the host element dirty.
    _subscription: Option<ListenerHandle>,
}

impl<T: Animatable + PartialEq + fmt::Debug> fmt::Debug for AnimatedField<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnimatedField")
            .field("target", &self.target)
            .field("attached", &self.controller.is_some())
            .finish()
    }
}

impl<T: Animatable + PartialEq> AnimatedField<T> {
    /// Construct a settled field. Both tween endpoints sit at `value`
    /// so subsequent reads return `value` until the first
    /// [`Self::set_target`].
    pub fn new(value: T) -> Self {
        Self {
            tween: Arc::new(Tween::new(value.clone(), value.clone())),
            target: value,
            last_animation: None,
            pending_replay: false,
            controller: None,
            animation: None,
            _subscription: None,
        }
    }

    /// Attach a controller against `ctx.scheduler()` and subscribe a
    /// value-change listener that marks the current element dirty via
    /// [`MountContext::observe_animation`]. Idempotent.
    pub fn attach(&mut self, ctx: &mut MountContext, invalidation: AnimationInvalidation) {
        if self.controller.is_some() {
            return;
        }
        let scheduler = Arc::clone(ctx.scheduler());
        self.attach_internal(&scheduler, invalidation);
        let animation = self
            .animation
            .as_ref()
            .expect("animation set above")
            .clone();
        self._subscription = match invalidation {
            AnimationInvalidation::Paint => ctx.observe_animation_paint(&animation),
            AnimationInvalidation::Layout => ctx.observe_animation(&animation),
        };
        self.replay_pending_animation();
    }

    /// Like [`Self::attach`] but takes the scheduler / dirty registry /
    /// element id directly. Used by elements that construct an
    /// `AnimatedField` lazily during `rebuild` (when an `Option<>`
    /// wrapping flips from `None` to `Some`) without re-entering
    /// `MountContext`. The caller must have cached these at mount time.
    ///
    /// `subscriber` is `Some((registry, id))` to install a value-change
    /// listener that marks `id` dirty; `None` to skip the subscription
    /// in isolated controller tests.
    pub fn attach_explicit(
        &mut self,
        scheduler: &Arc<SchedulerBinding>,
        subscriber: Option<(Arc<DirtyRegistry>, ElementId)>,
        invalidation: AnimationInvalidation,
    ) {
        if self.controller.is_some() {
            return;
        }
        self.attach_internal(scheduler, invalidation);
        if let Some((registry, id)) = subscriber {
            let animation = self
                .animation
                .as_ref()
                .expect("animation set above")
                .clone();
            let subscription = animation.add_listener(move || {
                registry.mark_dirty_with_kind(id, invalidation.dirty_kind());
            });
            self._subscription = Some(subscription);
        }
        self.replay_pending_animation();
    }

    /// Kick off a spec recorded before attachment or while an active field
    /// was detached. The endpoint pair was captured at the lifecycle
    /// boundary, so replay begins at the last sampled value.
    fn replay_pending_animation(&mut self) {
        if !self.pending_replay {
            return;
        }
        let Some(animation) = self.last_animation.clone() else {
            self.pending_replay = false;
            return;
        };
        let Some(controller) = &self.controller else {
            return;
        };
        controller.set_value(0.0);
        controller.animate_to(1.0, animation);
        self.pending_replay = false;
    }

    fn attach_internal(
        &mut self,
        scheduler: &Arc<SchedulerBinding>,
        invalidation: AnimationInvalidation,
    ) {
        let controller =
            AnimationController::with_options(scheduler, 0.0, 1.0, invalidation.schedules_layout());
        let animation: Arc<dyn Animation<T>> =
            Arc::clone(&self.tween).animate(controller.animation());
        self.controller = Some(controller);
        self.animation = Some(animation);
    }

    /// Detach the controller, animation, and listener. Active motion records
    /// the last sampled value as the next replay's begin. A completed field
    /// settles at its actual sampled value and will not replay on remount.
    pub fn detach(&mut self) {
        let Some(controller) = self.controller.as_ref() else {
            self._subscription = None;
            self.animation = None;
            return;
        };
        let current = self.value();
        let was_active = controller.is_animating();
        self._subscription = None;
        // Explicit `stop()` breaks the Arc<ControllerShared> ↔ ticker
        // callback cycle so the controller actually drops here rather
        // than living on inside the binding's ticker registration.
        if let Some(controller) = self.controller.take() {
            controller.stop();
        }
        self.animation = None;
        if was_active && self.last_animation.is_some() {
            self.tween.retarget(current, self.target.clone());
            self.pending_replay = true;
        } else {
            self.tween.retarget(current.clone(), current.clone());
            self.target = current;
            self.last_animation = None;
            self.pending_replay = false;
        }
    }

    /// Whether the field has been attached to a controller. Useful for
    /// idempotent attach callers (e.g. the `use_animated_state` hook
    /// re-checks each rebuild).
    #[inline]
    pub fn is_attached(&self) -> bool {
        self.controller.is_some()
    }

    /// Current rendered value. Returns the tween's `end` (== target)
    /// when no controller is attached.
    #[inline]
    pub fn value(&self) -> T {
        self.animation
            .as_ref()
            .map_or_else(|| self.tween.end(), |a| a.value())
    }

    /// Currently-armed target. Stable across in-flight progress.
    #[inline]
    pub fn target(&self) -> &T {
        &self.target
    }

    /// `true` if a controller-driven simulation is currently producing
    /// frames or a detached/pre-mount run is waiting to replay. Lifecycle
    /// predicates use this to distinguish pending motion from settled state.
    #[inline]
    pub fn is_animating(&self) -> bool {
        if let Some(controller) = &self.controller {
            controller.is_animating()
        } else {
            self.pending_replay
        }
    }

    /// Replace the settled value without animating. Used when the
    /// field needs to be re-seeded outside the normal retarget flow
    /// (e.g. matched-geometry layout discovering the first rect).
    pub fn reset_to(&mut self, value: T) {
        self.tween.retarget(value.clone(), value.clone());
        self.target = value;
        self.last_animation = None;
        self.pending_replay = false;
        if let Some(controller) = &self.controller {
            controller.set_value(0.0);
        }
    }

    /// Retarget toward `target`. `animation = None` snaps; `Some` preserves
    /// and runs the complete resolved specification. Returns `true` when
    /// the call actually changed something (target or active animation).
    pub fn set_target(&mut self, target: T, animation: Option<ResolvedAnimationSpec>) -> bool {
        let target_changed = self.target != target;
        let animation_changed = self.last_animation != animation;
        let was_animating = self.is_animating();

        if !(target_changed || (was_animating && animation_changed)) {
            return false;
        }

        let current = self.value();
        self.target = target.clone();
        self.last_animation = animation.clone();

        if let Some(animation) = animation {
            self.tween.retarget(current, target);
            if let Some(controller) = &self.controller {
                controller.set_value(0.0);
                controller.animate_to(1.0, animation);
                self.pending_replay = false;
            } else {
                self.pending_replay = true;
            }
            // Unmounted path: the tween now carries the from/to endpoints and
            // `pending_replay` preserves the resolved spec for attachment.
            // Until then `value()` returns `tween.end()` (the target).
        } else {
            // Snap.
            self.tween.retarget(target.clone(), target);
            self.pending_replay = false;
            if let Some(controller) = &self.controller {
                controller.set_value(0.0);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tokio::sync::mpsc;

    use super::{AnimatedField, AnimationInvalidation};
    use crate::animation::{
        AnimationChannel, AnimationClock, AnimationPolicy, AnimationSpec, FakeAnimationClock,
        Keyframes, ResolvedAnimationSpec, Transaction,
    };
    use crate::interaction::ElementId;
    use crate::reactive::DirtyRegistry;
    use crate::scheduler::SchedulerBinding;

    fn make_scheduler() -> (Arc<SchedulerBinding>, Instant) {
        let now = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(now));
        let (tx, _rx) = mpsc::channel(8);
        let scheduler = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
        (scheduler, now)
    }

    fn pump(scheduler: &Arc<SchedulerBinding>, now: Instant) {
        scheduler.handle_begin_frame(now);
        scheduler.handle_post_frame_callbacks();
    }

    fn resolve(spec: &AnimationSpec) -> ResolvedAnimationSpec {
        spec.resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
            .expect("normal policy preserves validated specs")
    }

    #[test]
    fn animated_field_preserves_delay() {
        let (scheduler, t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(&scheduler, None, AnimationInvalidation::Paint);
        let spec = AnimationSpec::linear(Duration::from_millis(60))
            .delay(Duration::from_millis(40))
            .unwrap();

        field.set_target(10.0, Some(resolve(&spec)));
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(39));
        assert_eq!(field.value(), 0.0);

        pump(&scheduler, t0 + Duration::from_millis(70));
        assert!((field.value() - 5.0).abs() < 0.01);
    }

    #[test]
    fn animated_field_preserves_keyframes() {
        let (scheduler, t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(&scheduler, None, AnimationInvalidation::Paint);
        let track = Keyframes::linear([
            (Duration::ZERO, 0.0),
            (Duration::from_millis(50), 0.8),
            (Duration::from_millis(100), 1.0),
        ])
        .unwrap();

        field.set_target(10.0, Some(resolve(&AnimationSpec::keyframes(track))));
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(50));

        assert!((field.value() - 8.0).abs() < 0.01);
    }

    #[test]
    fn animated_field_preserves_repeat_and_autoreverse() {
        let (scheduler, t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(&scheduler, None, AnimationInvalidation::Paint);
        let spec = AnimationSpec::linear(Duration::from_millis(40))
            .repeat(1, true)
            .unwrap();

        field.set_target(10.0, Some(resolve(&spec)));
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(40));
        assert_eq!(field.value(), 10.0);
        pump(&scheduler, t0 + Duration::from_millis(60));
        assert!((field.value() - 5.0).abs() < 0.01);
        pump(&scheduler, t0 + Duration::from_millis(80));
        assert_eq!(field.value(), 0.0);
    }

    #[test]
    fn animated_field_pre_mount_replays_resolved_spec_unchanged() {
        let (scheduler, t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        let authored = AnimationSpec::linear(Duration::from_millis(50))
            .delay(Duration::from_millis(30))
            .unwrap()
            .repeat(1, true)
            .unwrap();
        let resolved = resolve(&authored);

        field.set_target(10.0, Some(resolved.clone()));
        assert_eq!(field.last_animation.as_ref(), Some(&resolved));
        assert!(field.is_animating());

        field.attach_explicit(&scheduler, None, AnimationInvalidation::Paint);
        assert_eq!(field.last_animation.as_ref(), Some(&resolved));
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(29));
        assert_eq!(field.value(), 0.0);
        pump(&scheduler, t0 + Duration::from_millis(55));
        assert!((field.value() - 5.0).abs() < 0.01);
    }

    #[test]
    fn disabled_policy_snaps_without_fake_tween() {
        let (scheduler, _t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(&scheduler, None, AnimationInvalidation::Paint);
        let transaction = Transaction::animated(AnimationSpec::linear(Duration::from_secs(1)))
            .with_policy(AnimationPolicy::Disabled);

        assert!(
            transaction
                .effective_animation(AnimationChannel::Opacity)
                .is_none()
        );
        field.set_target(
            10.0,
            transaction.effective_animation(AnimationChannel::Opacity),
        );

        assert_eq!(field.value(), 10.0);
        assert!(!field.is_animating());
        assert_eq!(scheduler.transient_callback_count(), 0);
    }

    #[test]
    fn invalidation_mode_controls_dirty_lane_and_ticker_layout_flag() {
        let (paint_scheduler, paint_t0) = make_scheduler();
        let paint_registry = Arc::new(DirtyRegistry::new());
        let paint_id = ElementId::new();
        let mut paint_field = AnimatedField::new(0.0_f32);
        paint_field.attach_explicit(
            &paint_scheduler,
            Some((Arc::clone(&paint_registry), paint_id)),
            AnimationInvalidation::Paint,
        );
        paint_field.set_target(
            1.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(20)))),
        );
        assert_eq!(paint_scheduler.layout_affecting_count(), 0);
        pump(&paint_scheduler, paint_t0);
        pump(&paint_scheduler, paint_t0 + Duration::from_millis(10));
        assert!(paint_registry.is_paint_only(paint_id));
        assert!(!paint_registry.is_dirty(paint_id));

        let (layout_scheduler, layout_t0) = make_scheduler();
        let layout_registry = Arc::new(DirtyRegistry::new());
        let layout_id = ElementId::new();
        let mut layout_field = AnimatedField::new(0.0_f32);
        layout_field.attach_explicit(
            &layout_scheduler,
            Some((Arc::clone(&layout_registry), layout_id)),
            AnimationInvalidation::Layout,
        );
        layout_field.set_target(
            1.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(20)))),
        );
        assert_eq!(layout_scheduler.layout_affecting_count(), 1);
        pump(&layout_scheduler, layout_t0);
        pump(&layout_scheduler, layout_t0 + Duration::from_millis(10));
        assert!(layout_registry.is_dirty(layout_id));
        assert!(!layout_registry.is_paint_only(layout_id));
    }

    #[test]
    fn completed_autoreverse_detach_remount_does_not_replay() {
        let (first_scheduler, first_t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(&first_scheduler, None, AnimationInvalidation::Paint);
        let autoreverse = AnimationSpec::linear(Duration::from_millis(20))
            .repeat(1, true)
            .unwrap();
        field.set_target(10.0, Some(resolve(&autoreverse)));
        pump(&first_scheduler, first_t0);
        pump(&first_scheduler, first_t0 + Duration::from_millis(40));
        assert_eq!(field.value(), 0.0);
        assert!(!field.is_animating());

        field.detach();
        assert_eq!(field.value(), 0.0);
        assert_eq!(*field.target(), 0.0);
        assert!(!field.is_animating());

        let (second_scheduler, _second_t0) = make_scheduler();
        field.attach_explicit(&second_scheduler, None, AnimationInvalidation::Paint);
        assert_eq!(field.value(), 0.0);
        assert!(!field.is_animating());
        assert_eq!(second_scheduler.transient_callback_count(), 0);
    }

    #[test]
    fn active_detach_remount_continues_from_sampled_value() {
        let (first_scheduler, first_t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(&first_scheduler, None, AnimationInvalidation::Paint);
        field.set_target(
            10.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(100)))),
        );
        pump(&first_scheduler, first_t0);
        pump(&first_scheduler, first_t0 + Duration::from_millis(40));
        let sampled = field.value();
        assert!((sampled - 4.0).abs() < 0.01);

        field.detach();
        assert!(field.is_animating());
        assert_eq!(first_scheduler.transient_callback_count(), 0);

        let (second_scheduler, second_t0) = make_scheduler();
        field.attach_explicit(&second_scheduler, None, AnimationInvalidation::Paint);
        assert!(
            (field.value() - sampled).abs() < 0.01,
            "remount must begin at sampled {sampled}, got {}",
            field.value(),
        );
        assert!(field.is_animating());
        pump(&second_scheduler, second_t0);
        pump(&second_scheduler, second_t0 + Duration::from_millis(20));
        assert!(field.value() > sampled);
    }
}
