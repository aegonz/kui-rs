//! Push-based animated field for element-owned values.
//!
//! Wraps the standard
//! [`AnimationController`] + [`Tween<T>`] + [`Animation<T>`] +
//! [`ListenerHandle`] quartet behind a small `set_target` API so consumers
//! do not each re-declare controller, tween, animation, and subscription
//! state.
//!
//! Before attachment, reads fall back to the inline target
//! (`target() == value()`). Until its owner mounts, [`Self::set_target`]
//! records the complete resolved specification for replay on attach. That
//! keeps unmounted unit tests working without collapsing authored semantics.
//! A mounted field without a controller has already shown its target, so an
//! animated target it cannot run lands at once and nothing is replayed.

use std::fmt;
use std::sync::Arc;

use super::{
    Animatable, Animation, AnimationController, AnimationExt, ListenerHandle,
    ResolvedAnimationSpec, Tween,
};
use crate::component::BuildContext;
use crate::frame::{Activity, Lane};
use crate::interaction::ElementId;
use crate::lifecycle::MountContext;
use crate::reactive::DirtyRegistry;
use crate::scheduler::SchedulerBinding;

#[cfg(test)]
thread_local! {
    static TEST_CONTROLLER_CREATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Push-based animator over `T: Animatable + PartialEq`.
///
/// `Debug` is implemented to print only the target — the controller
/// and listener-handle internals are not interesting at the
/// element-debug level, and they're not `Debug` themselves anyway.
pub(crate) struct AnimatedField<T: Animatable + PartialEq> {
    // Settled fields need only their target. A requested animation or eager
    // attachment creates the shared tween, which is then reused on retarget.
    tween: Option<Arc<Tween<T>>>,
    target: T,
    last_animation: Option<ResolvedAnimationSpec>,
    pending_replay: bool,
    /// Set from the owner's mount to its unmount. A mounted field without a
    /// controller is on screen at its target, so it never holds a replay: one
    /// started later would begin at a value the screen has already left.
    mounted: bool,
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
    #[cfg(test)]
    pub(crate) fn test_controller_creations() -> usize {
        TEST_CONTROLLER_CREATIONS.with(std::cell::Cell::get)
    }

    /// Construct a settled field with an inline target at `value`, so
    /// subsequent reads return `value` until the first
    /// [`Self::set_target`].
    pub fn new(value: T) -> Self {
        Self {
            tween: None,
            target: value,
            last_animation: None,
            pending_replay: false,
            mounted: false,
            controller: None,
            animation: None,
            _subscription: None,
        }
    }

    /// Tell a field whether its owner is mounted. A field that its owner
    /// creates on a rebuild, between the owner's mount and unmount, sees
    /// neither, and is on screen at its target all the same.
    #[must_use]
    pub fn owner_mounted(mut self, mounted: bool) -> Self {
        self.mounted = mounted;
        self
    }

    /// Mount fields whose pre-mount or detached animation needs replay.
    /// Settled fields attach on their first animated rebuild instead.
    pub fn attach_if_pending(&mut self, ctx: &mut MountContext, lane: Lane, activity: Activity) {
        self.mounted = true;
        if self.pending_replay {
            self.attach(ctx, lane, activity);
        }
    }

    /// Attach a controller against `ctx.scheduler()` whose runs fire on
    /// `lane` with `activity`, and subscribe a value-change listener that
    /// marks the current element on `lane` ([`MountContext::observe`]).
    /// Idempotent.
    pub fn attach(&mut self, ctx: &mut MountContext, lane: Lane, activity: Activity) {
        self.mounted = true;
        if self.controller.is_some() {
            return;
        }
        let scheduler = Arc::clone(ctx.scheduler());
        self.attach_internal(&scheduler, lane, activity);
        let animation = self
            .animation
            .as_ref()
            .expect("animation set above")
            .clone();
        self._subscription = ctx.observe(&animation, lane);
        self.replay_pending_animation();
    }

    /// Like [`Self::attach`], but takes the scheduler, dirty registry and
    /// element id directly. Elements that construct an `AnimatedField`
    /// lazily during `rebuild` use it. `subscriber` is `Some((registry, id))`
    /// to mark `id` on `lane` on every value change, and `None` to skip the
    /// subscription in isolated controller tests.
    pub fn attach_explicit(
        &mut self,
        scheduler: &Arc<SchedulerBinding>,
        subscriber: Option<(Arc<DirtyRegistry>, ElementId)>,
        lane: Lane,
        activity: Activity,
    ) {
        if self.controller.is_some() {
            return;
        }
        self.attach_internal(scheduler, lane, activity);
        if let Some((registry, id)) = subscriber {
            let animation = self
                .animation
                .as_ref()
                .expect("animation set above")
                .clone();
            self._subscription = Some(animation.add_listener(move || registry.mark_lane(id, lane)));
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
        lane: Lane,
        activity: Activity,
    ) {
        #[cfg(test)]
        TEST_CONTROLLER_CREATIONS.with(|count| count.set(count.get() + 1));
        let controller = AnimationController::new(scheduler, lane, activity);
        let tween = self
            .tween
            .get_or_insert_with(|| Arc::new(Tween::new(self.target.clone(), self.target.clone())));
        let animation: Arc<dyn Animation<T>> = Arc::clone(tween).animate(controller.animation());
        self.controller = Some(controller);
        self.animation = Some(animation);
    }

    /// Detach the controller, animation, and listener. Active motion records
    /// the last sampled value as the next replay's begin. A completed field
    /// settles at its actual sampled value and will not replay on remount.
    pub fn detach(&mut self) {
        self.mounted = false;
        let Some(controller) = self.controller.as_ref() else {
            self._subscription = None;
            self.animation = None;
            return;
        };
        let current = self.value();
        let was_active = controller.is_animating();
        self._subscription = None;
        // Explicit `stop()` pauses the controller's frame registration, so
        // the binding stops firing it even while another handle keeps the
        // controller alive.
        if let Some(controller) = self.controller.take() {
            controller.stop();
        }
        self.animation = None;
        if was_active && self.last_animation.is_some() {
            self.retarget_tween(current, self.target.clone());
            self.pending_replay = true;
        } else {
            self.retarget_tween(current.clone(), current.clone());
            self.target = current;
            self.last_animation = None;
            self.pending_replay = false;
        }
    }

    /// Whether the field has been attached to a controller. Useful for
    /// idempotent attach callers that re-check on each rebuild.
    #[inline]
    pub fn is_attached(&self) -> bool {
        self.controller.is_some()
    }

    /// Current rendered value. Returns the inline target
    /// when no controller is attached.
    #[inline]
    pub fn value(&self) -> T {
        self.animation
            .as_ref()
            .map_or_else(|| self.target.clone(), |a| a.value())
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
    /// (e.g. a layout pass discovering the first value).
    pub fn reset_to(&mut self, value: T) {
        self.retarget_tween(value.clone(), value.clone());
        self.target = value;
        self.last_animation = None;
        self.pending_replay = false;
        if let Some(controller) = &self.controller {
            controller.set_value(0.0);
        }
    }

    /// Settle at `value` without animating and without notifying the value
    /// listener: stop any running motion where it is and pin the tween to
    /// `value`. For an owner that has nothing on screen drawn from this
    /// field, so nothing needs repainting, or one that repaints in the pass
    /// that settles it, as a scroll view laying itself out does.
    /// [`Self::reset_to`] and a [`Self::set_target`] with no animation
    /// rewind the controller, which notifies whenever an earlier animation
    /// moved it and so marks the owner for another frame.
    pub fn settle_unnotified(&mut self, value: T) {
        if let Some(controller) = &self.controller {
            controller.stop();
        }
        self.retarget_tween(value.clone(), value.clone());
        self.target = value;
        self.last_animation = None;
        self.pending_replay = false;
    }

    fn retarget_tween(&mut self, begin: T, end: T) {
        if let Some(tween) = &self.tween {
            tween.retarget(begin, end);
        }
    }

    /// [`Self::set_target`] for a rebuild through `ctx`: the scheduler and
    /// dirty registry of [`Self::set_target_attaching`] are the context's.
    /// The value listener marks `owner_id`, the element that owns the field,
    /// whatever element `ctx` currently names.
    pub fn set_target_with_context(
        &mut self,
        target: T,
        animation: Option<ResolvedAnimationSpec>,
        ctx: &BuildContext<'_>,
        owner_id: ElementId,
        lane: Lane,
        activity: Activity,
    ) -> bool {
        self.set_target_attaching(
            target,
            animation,
            ctx.scheduler(),
            ctx.dirty_registry().map(|registry| (registry, owner_id)),
            lane,
            activity,
        )
    }

    /// [`Self::set_target`] for a field that builds its controller on
    /// demand: a field without one is attached to `scheduler` when, and only
    /// when, this update starts motion, with a value listener that marks the
    /// `subscriber` element on `lane`. Without a scheduler the update is
    /// exactly `set_target`: recorded for replay before mount, landing at
    /// once on a mounted field.
    pub fn set_target_attaching(
        &mut self,
        target: T,
        animation: Option<ResolvedAnimationSpec>,
        scheduler: Option<&Arc<SchedulerBinding>>,
        subscriber: Option<(&Arc<DirtyRegistry>, ElementId)>,
        lane: Lane,
        activity: Activity,
    ) -> bool {
        if self.controller.is_none()
            && animation.is_some()
            && (self.target != target || self.pending_replay)
            && let Some(scheduler) = scheduler
        {
            let subscriber = subscriber.map(|(registry, id)| (Arc::clone(registry), id));
            self.attach_explicit(scheduler, subscriber, lane, activity);
        }
        self.set_target(target, animation)
    }

    /// Retarget toward `target`. `animation = None` snaps; `Some` preserves
    /// and runs the complete resolved specification, or records it for
    /// replay while the owner is not mounted. A mounted field without a
    /// controller snaps whatever the animation. Returns `true` when
    /// the call actually changed something (target or active animation).
    pub fn set_target(&mut self, target: T, animation: Option<ResolvedAnimationSpec>) -> bool {
        // Nothing can run the specification now, and the screen already
        // shows the target this change replaces: a replay recorded here
        // would later restart from that old value.
        let animation = animation.filter(|_| self.controller.is_some() || !self.mounted);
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
            if let Some(tween) = &self.tween {
                tween.retarget(current, target);
            } else {
                // The tween exists from the first animated target on; a
                // settled field holds only its target. It keeps the value a
                // replay begins at while unattached reads return the target.
                self.tween = Some(Arc::new(Tween::new(current, target)));
            }
            if let Some(controller) = &self.controller {
                controller.set_value(0.0);
                controller.animate_to(1.0, animation);
                self.pending_replay = false;
            } else {
                // Attachment runs the recorded specification between the
                // tween's endpoints. Reads return the target until then.
                self.pending_replay = true;
            }
        } else {
            // Snap.
            self.retarget_tween(target.clone(), target);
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

    use super::AnimatedField;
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
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
        (scheduler, now)
    }

    fn pump(scheduler: &Arc<SchedulerBinding>, now: Instant) {
        scheduler.fire_at(now);
    }

    fn resolve(spec: &AnimationSpec) -> ResolvedAnimationSpec {
        spec.resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
            .expect("normal policy preserves validated specs")
    }

    #[test]
    fn field_storage_is_no_larger_than_with_a_mandatory_tween() {
        use std::mem::size_of;

        // The same members with a mandatory tween `Arc`, whose niche an
        // enclosing `Option` can use. Leaves that may have no field store
        // `Option<AnimatedField<_>>` inline, so its size counts too.
        #[allow(dead_code)]
        struct EagerLayout<T: super::Animatable + PartialEq> {
            tween: Arc<super::Tween<T>>,
            target: T,
            last_animation: Option<ResolvedAnimationSpec>,
            pending_replay: bool,
            controller: Option<super::AnimationController>,
            animation: Option<Arc<dyn super::Animation<T>>>,
            subscription: Option<super::ListenerHandle>,
        }

        let sizes = [
            (
                "Color",
                size_of::<AnimatedField<crate::Color>>(),
                size_of::<EagerLayout<crate::Color>>(),
            ),
            (
                "Option<Color>",
                size_of::<Option<AnimatedField<crate::Color>>>(),
                size_of::<Option<EagerLayout<crate::Color>>>(),
            ),
            (
                "f32",
                size_of::<AnimatedField<f32>>(),
                size_of::<EagerLayout<f32>>(),
            ),
            (
                "Option<f32>",
                size_of::<Option<AnimatedField<f32>>>(),
                size_of::<Option<EagerLayout<f32>>>(),
            ),
        ];
        for (name, lazy, eager) in sizes {
            eprintln!("field storage {name}: optional tween={lazy}, mandatory tween={eager}");
        }
        for (name, lazy, eager) in sizes {
            assert!(
                lazy <= eager,
                "an optional tween grew {name} from {eager} to {lazy} bytes"
            );
        }
    }

    #[test]
    fn building_a_settled_field_allocates_nothing() {
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        let field = AnimatedField::new(crate::Color::RED);
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
        eprintln!(
            "settled field build: {} allocations, {} bytes",
            delta.allocs, delta.alloc_bytes
        );
        assert_eq!(delta.allocs, 0);
        assert_eq!(field.value(), crate::Color::RED);
    }

    #[test]
    fn snapping_and_resetting_allocate_nothing_even_for_nan() {
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        let mut field = AnimatedField::new(0.0_f32);
        field.set_target(f32::NAN, None);
        field.reset_to(f32::NAN);
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(
            delta.allocs, 0,
            "snapping needs no shared tween, including NaN"
        );
        assert!(field.value().is_nan());
        assert!(field.tween.is_none());
        assert!(!field.is_attached());
        assert!(!field.is_animating());
    }

    #[tokio::test]
    async fn an_animated_target_set_before_mount_without_a_scheduler_replays_at_mount() {
        use crate::component::BuildContext;
        use crate::environment::Environment;
        use crate::frame::{Activity, Lane};
        use crate::lifecycle::MountContext;

        let environment = Environment::new();
        let ctx = BuildContext::new(&environment);
        let (scheduler, t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        let spec = Some(resolve(&AnimationSpec::linear(Duration::from_millis(100))));
        assert!(field.set_target_with_context(
            10.0,
            spec,
            &ctx,
            ElementId::new(),
            Lane::Paint,
            Activity::Essential,
        ));
        assert!(!field.is_attached());
        assert!(field.is_animating());
        assert_eq!(field.value(), 10.0);
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        field.attach_if_pending(&mut mount, Lane::Paint, Activity::Essential);
        assert!(field.is_attached());
        assert_eq!(field.value(), 0.0);
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(50));
        assert!((field.value() - 5.0).abs() < 0.01);
        field.detach();
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    /// A mounted field at `0.0` whose animated change to `10.0` arrived
    /// through a context without a scheduler.
    fn mounted_field_changed_without_a_scheduler(
        scheduler: &Arc<SchedulerBinding>,
        environment: &crate::environment::Environment,
        owner_id: ElementId,
    ) -> AnimatedField<f32> {
        use crate::component::BuildContext;
        use crate::frame::{Activity, Lane};
        use crate::lifecycle::MountContext;

        let mut field = AnimatedField::new(0.0_f32);
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        field.attach_if_pending(&mut mount, Lane::Paint, Activity::Essential);
        assert!(!field.is_attached());

        let without_scheduler = BuildContext::new(environment);
        assert!(field.set_target_with_context(
            10.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(100)))),
            &without_scheduler,
            owner_id,
            Lane::Paint,
            Activity::Essential,
        ));
        assert!(!field.is_attached());
        assert_eq!(field.value(), 10.0);
        field
    }

    #[tokio::test]
    async fn a_mounted_field_changed_without_a_scheduler_never_returns_toward_its_old_value() {
        use crate::component::BuildContext;
        use crate::environment::Environment;
        use crate::frame::{Activity, Lane};

        let environment = Environment::new();
        let (scheduler, t0) = make_scheduler();
        let owner_id = ElementId::new();
        let mut field =
            mounted_field_changed_without_a_scheduler(&scheduler, &environment, owner_id);

        let mut with_scheduler = BuildContext::new(&environment);
        with_scheduler.set_scheduler(scheduler.clone());
        let created = AnimatedField::<f32>::test_controller_creations();
        let changed = field.set_target_with_context(
            10.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(80)))),
            &with_scheduler,
            owner_id,
            Lane::Paint,
            Activity::Essential,
        );
        assert_eq!(field.value(), 10.0, "an unchanged target has no motion");
        for ms in [0, 10, 40, 80, 100, 200] {
            pump(&scheduler, t0 + Duration::from_millis(ms));
            assert_eq!(field.value(), 10.0, "at {ms} ms");
        }
        assert!(!changed);
        assert_eq!(AnimatedField::<f32>::test_controller_creations(), created);
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_mounted_field_changed_without_a_scheduler_is_settled_across_a_remount() {
        use crate::environment::Environment;
        use crate::frame::{Activity, Lane};
        use crate::lifecycle::MountContext;

        let environment = Environment::new();
        let (scheduler, t0) = make_scheduler();
        let mut field =
            mounted_field_changed_without_a_scheduler(&scheduler, &environment, ElementId::new());
        assert!(
            !field.is_animating(),
            "a mounted field that shows its target has no motion left to run"
        );

        field.detach();
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        field.attach_if_pending(&mut mount, Lane::Paint, Activity::Essential);
        assert!(!field.is_attached());
        pump(&scheduler, t0);
        assert_eq!(field.value(), 10.0);
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_mounted_field_changed_without_a_scheduler_animates_next_from_the_value_it_shows() {
        use crate::component::BuildContext;
        use crate::environment::Environment;
        use crate::frame::{Activity, Lane};

        let environment = Environment::new();
        let (scheduler, t0) = make_scheduler();
        let owner_id = ElementId::new();
        let mut field =
            mounted_field_changed_without_a_scheduler(&scheduler, &environment, owner_id);
        let mut shown = AnimatedField::new(10.0_f32);
        shown.attach_explicit(&scheduler, None, Lane::Paint, Activity::Essential);

        let mut with_scheduler = BuildContext::new(&environment);
        with_scheduler.set_scheduler(scheduler.clone());
        let spec = Some(resolve(&AnimationSpec::linear(Duration::from_millis(80))));
        assert!(field.set_target_with_context(
            20.0,
            spec.clone(),
            &with_scheduler,
            owner_id,
            Lane::Paint,
            Activity::Essential,
        ));
        shown.set_target(20.0, spec);
        assert_eq!(field.value(), 10.0);
        for ms in [0, 10, 40, 80, 100] {
            pump(&scheduler, t0 + Duration::from_millis(ms));
            assert_eq!(field.value(), shown.value(), "at {ms} ms");
        }
        assert_eq!(field.value(), 20.0);
        field.detach();
        shown.detach();
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_field_changed_while_unmounted_replays_at_its_next_mount() {
        use crate::component::BuildContext;
        use crate::environment::Environment;
        use crate::frame::{Activity, Lane};
        use crate::lifecycle::MountContext;

        let environment = Environment::new();
        let (scheduler, t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        field.attach_if_pending(&mut mount, Lane::Paint, Activity::Essential);
        field.detach();

        let without_scheduler = BuildContext::new(&environment);
        assert!(field.set_target_with_context(
            10.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(100)))),
            &without_scheduler,
            ElementId::new(),
            Lane::Paint,
            Activity::Essential,
        ));
        assert!(field.is_animating());

        field.attach_if_pending(&mut mount, Lane::Paint, Activity::Essential);
        assert!(field.is_attached());
        assert_eq!(field.value(), 0.0);
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(50));
        assert!((field.value() - 5.0).abs() < 0.01);
        field.detach();
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn a_spring_started_by_the_first_animated_change_matches_an_eagerly_attached_field() {
        use crate::component::BuildContext;
        use crate::environment::Environment;
        use crate::frame::{Activity, Lane};

        let environment = Environment::new();
        let (scheduler, t0) = make_scheduler();
        let mut ctx = BuildContext::new(&environment);
        ctx.set_scheduler(scheduler.clone());
        let mut eager = AnimatedField::new(0.0_f32);
        eager.attach_explicit(&scheduler, None, Lane::Layout, Activity::Essential);
        let mut lazy = AnimatedField::new(0.0_f32);
        let owner_id = ElementId::new();
        let spec = Some(resolve(&AnimationSpec::spring(
            crate::animation::Spring::new(1.0, 100.0, 5.0).unwrap(),
        )));
        let before = AnimatedField::<f32>::test_controller_creations();
        assert!(!lazy.set_target_with_context(
            0.0,
            spec.clone(),
            &ctx,
            owner_id,
            Lane::Layout,
            Activity::Essential
        ));
        assert_eq!(AnimatedField::<f32>::test_controller_creations(), before);
        lazy.set_target_with_context(
            10.0,
            spec.clone(),
            &ctx,
            owner_id,
            Lane::Layout,
            Activity::Essential,
        );
        eager.set_target(10.0, spec.clone());
        assert_eq!(
            AnimatedField::<f32>::test_controller_creations(),
            before + 1
        );
        for ms in [0, 8, 16, 32, 64] {
            pump(&scheduler, t0 + Duration::from_millis(ms));
            assert_eq!(lazy.value(), eager.value());
            assert_eq!(
                lazy.controller.as_ref().unwrap().velocity(),
                eager.controller.as_ref().unwrap().velocity()
            );
        }
        let sampled = lazy.value();
        lazy.set_target_with_context(
            -5.0,
            spec.clone(),
            &ctx,
            owner_id,
            Lane::Layout,
            Activity::Essential,
        );
        eager.set_target(-5.0, spec);
        assert_eq!(lazy.value(), sampled);
        assert_eq!(lazy.value(), eager.value());
        for ms in [64, 80, 120, 200, 500] {
            pump(&scheduler, t0 + Duration::from_millis(ms));
            assert_eq!(lazy.value(), eager.value());
            assert_eq!(
                lazy.controller.as_ref().unwrap().velocity(),
                eager.controller.as_ref().unwrap().velocity()
            );
        }
        assert_eq!(
            AnimatedField::<f32>::test_controller_creations(),
            before + 1
        );
        assert_eq!(scheduler.registration_stats().layout, 2);
        lazy.detach();
        eager.detach();
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn animated_field_preserves_delay() {
        let (scheduler, t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(
            &scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
        field.attach_explicit(
            &scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
        field.attach_explicit(
            &scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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

        field.attach_explicit(
            &scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
        field.attach_explicit(
            &scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn lane_controls_dirty_marks_and_layout_stats() {
        let (paint_scheduler, paint_t0) = make_scheduler();
        let paint_registry = Arc::new(DirtyRegistry::new());
        let paint_id = ElementId::new();
        let mut paint_field = AnimatedField::new(0.0_f32);
        paint_field.attach_explicit(
            &paint_scheduler,
            Some((Arc::clone(&paint_registry), paint_id)),
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        paint_field.set_target(
            1.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(20)))),
        );
        assert_eq!(paint_scheduler.registration_stats().layout, 0);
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
            crate::frame::Lane::Layout,
            crate::frame::Activity::Essential,
        );
        layout_field.set_target(
            1.0,
            Some(resolve(&AnimationSpec::linear(Duration::from_millis(20)))),
        );
        assert_eq!(layout_scheduler.registration_stats().layout, 1);
        pump(&layout_scheduler, layout_t0);
        pump(&layout_scheduler, layout_t0 + Duration::from_millis(10));
        // KUI v2 V1: a Layout-lane tick is an attributed relayout plus a
        // repaint, never a rebuild (PERF-06).
        assert!(layout_registry.is_layout_changed(layout_id));
        assert!(layout_registry.is_paint_only(layout_id));
        assert!(!layout_registry.is_dirty(layout_id));
    }

    #[test]
    fn settling_unnotified_stops_motion_at_the_value_and_marks_nothing() {
        let (scheduler, t0) = make_scheduler();
        let registry = Arc::new(DirtyRegistry::new());
        let id = ElementId::new();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(
            &scheduler,
            Some((Arc::clone(&registry), id)),
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        let linear = resolve(&AnimationSpec::linear(Duration::from_millis(100)));
        field.set_target(1.0, Some(linear.clone()));
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(40));
        assert!(field.is_animating());
        registry.clear();

        field.settle_unnotified(0.0);

        assert_eq!(field.value(), 0.0);
        assert_eq!(*field.target(), 0.0);
        assert!(!field.is_animating());
        assert_eq!(scheduler.registration_stats().firing(), 0);
        assert!(
            !registry.has_dirty(),
            "settling unnotified must not mark the owner for another frame"
        );
        // The next animated change starts from the settled value.
        field.set_target(1.0, Some(linear));
        assert_eq!(field.value(), 0.0);
        assert!(field.is_animating());

        // Once that animation has run to its end, a snap through
        // `set_target` would rewind the controller and mark the owner;
        // settling marks nothing.
        let t1 = t0 + Duration::from_millis(200);
        pump(&scheduler, t1);
        pump(&scheduler, t1 + Duration::from_millis(200));
        assert!(!field.is_animating(), "precondition: the animation ended");
        registry.clear();

        field.settle_unnotified(4.0);

        assert_eq!(field.value(), 4.0);
        assert!(
            !registry.has_dirty(),
            "settling after a completed animation must not mark the owner"
        );
    }

    #[test]
    fn completed_autoreverse_detach_remount_does_not_replay() {
        let (first_scheduler, first_t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(
            &first_scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
        field.attach_explicit(
            &second_scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        assert_eq!(field.value(), 0.0);
        assert!(!field.is_animating());
        assert_eq!(second_scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn active_detach_remount_continues_from_sampled_value() {
        let (first_scheduler, first_t0) = make_scheduler();
        let mut field = AnimatedField::new(0.0_f32);
        field.attach_explicit(
            &first_scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
        assert_eq!(first_scheduler.registration_stats().firing(), 0);

        let (second_scheduler, second_t0) = make_scheduler();
        field.attach_explicit(
            &second_scheduler,
            None,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
