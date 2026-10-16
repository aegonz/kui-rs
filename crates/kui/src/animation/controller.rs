//! Flutter-style `AnimationController` and `Animation<T>` surface.
//!
//! [`AnimationController`] drives a `f64` value through a frame registration
//! on a [`SchedulerBinding`], evaluating a [`Simulation`] at each frame and
//! firing value + status listeners. It is the canonical animation
//! primitive — every higher-level shape ([`Tween<T>`],
//! [`CurvedAnimation`], and implicit-animation helpers) is a
//! consumer of `Animation<f64>` produced by a controller.
//!
//! ## One registration per controller
//!
//! A controller creates its [`FrameRegistration`] on its first run and keeps
//! it for its lifetime. Each firing samples whichever run is active at that
//! moment. Starting or retargeting a run resumes the registration, and
//! stopping or cancelling pauses it; a terminal sample pauses it through the
//! closure's own `Break`, which keeps the closure (STATE-04). Retargets
//! therefore never add registrations, including while no `fire` runs to
//! sweep dropped ones (an occluded window).
//!
//! ## Simulation-driven shape
//!
//! The controller does not know about curves or durations directly. It
//! installs a `Box<dyn Simulation>` and, on each tick, evaluates one coherent
//! `SimulationSample`, caches its value and velocity, and uses its `finished`
//! flag to decide when to transition status and pause its registration. This
//! matches Flutter's
//! `_AnimationController._tick(elapsed)` shape one-for-one and means
//! consumers can supply any `Simulation` impl —
//! [`TweenSimulation`](crate::animation::TweenSimulation),
//! [`SpringSimulation`](crate::animation::SpringSimulation),
//! [`FrictionSimulation`](crate::animation::FrictionSimulation),
//! [`KeyframeSimulation`](crate::animation::KeyframeSimulation), or a
//! custom one — without the controller caring how the value is shaped.
//!
//! [`AnimationController::animate_to`] compiles a complete policy-resolved
//! specification from the controller's current value and cached velocity.
//! [`AnimationController::animate_with`] remains the raw physics path.
//!
//! ## Listener model
//!
//! `add_listener` returns a [`ListenerHandle`] whose drop unregisters
//! the callback. Internally listeners are stored as `Weak<dyn Fn>` so
//! the controller never out-lives orphaned callbacks; if you don't hold
//! the handle, your listener is gone the next frame.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use smallvec::SmallVec;
use tokio::sync::oneshot;

use super::{
    Animatable, CompiledTimeline, Curve, ResolvedAnimationSpec, Simulation, SimulationSample,
};
use crate::frame::{Activity, ControlFlow, FrameInfo, Lane};
use crate::interaction::ElementId;
use crate::scheduler::{FrameRegistration, SchedulerBinding};

/// How an animation triggered by [`AnimationController::animate_to`] or
/// [`AnimationController::animate_with`] concluded.
///
/// Mirrors Flutter's `TickerFuture` resolve-or-cancel split. Dropping the
/// returned [`AnimationFuture`] without awaiting it is fine — the
/// animation still drives via the controller's frame registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationCompletion {
    /// Animation reached its natural terminal status (Completed or
    /// Dismissed). The controller's `status()` is now
    /// `AnimationStatus::Completed` / `AnimationStatus::Dismissed`.
    Completed,
    /// Animation was interrupted before reaching its terminal status —
    /// `stop()` was called, `set_value()` snapped the value, or another
    /// `animate_*` call replaced the simulation in flight.
    Canceled,
}

/// Future returned by [`AnimationController::animate_to`] and friends.
///
/// Resolves with [`AnimationCompletion::Completed`] when the animation
/// reaches its natural end, or [`AnimationCompletion::Canceled`] when
/// the animation is interrupted (a new `animate_*` call, `stop()`,
/// `set_value()`, or the controller being dropped).
///
/// This type is NOT `#[must_use]` on purpose: many call sites
/// fire-and-forget animations and don't care about completion. Callers
/// that DO care can `.await` the future; callers that don't can
/// discard it without warning.
pub struct AnimationFuture {
    rx: oneshot::Receiver<AnimationCompletion>,
}

impl AnimationFuture {
    /// Build a future that resolves immediately with `outcome`. Used
    /// for the zero-duration short-circuit in
    /// [`AnimationController::install_simulation`].
    fn immediate(outcome: AnimationCompletion) -> Self {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(outcome);
        Self { rx }
    }
}

impl Future for AnimationFuture {
    type Output = AnimationCompletion;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.rx).poll(cx) {
            Poll::Ready(Ok(outcome)) => Poll::Ready(outcome),
            // Sender dropped without a final send — treat as cancelled.
            // Happens when the controller (and therefore its state) is
            // dropped mid-animation.
            Poll::Ready(Err(_)) => Poll::Ready(AnimationCompletion::Canceled),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Where in its run an animation currently sits.
///
/// Mirrors Flutter's `AnimationStatus`. Notifications are fired once per
/// actual enum transition; replacing a run without changing direction, or an
/// immediate run that is already at its terminal status, does not repeat the
/// current status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimationStatus {
    /// Stopped at the lower bound (typically 0.0).
    Dismissed,
    /// Running from lower → upper.
    Forward,
    /// Running from upper → lower.
    Reverse,
    /// Stopped at the upper bound (typically 1.0).
    Completed,
}

impl AnimationStatus {
    /// Whether the animation is currently moving.
    #[inline]
    pub const fn is_animating(self) -> bool {
        matches!(self, Self::Forward | Self::Reverse)
    }
}

type ValueListener = dyn Fn() + Send + Sync;
type StatusListener = dyn Fn(AnimationStatus) + Send + Sync;
type StatusNotification = (AnimationStatus, u64, SmallVec<[Arc<StatusListener>; 4]>);

/// Opaque handle returned by listener registration. Dropping it
/// unregisters the listener at the next firing point.
///
/// Each handle owns the `Arc` that keeps the underlying closure alive.
/// The controller only holds `Weak` references — so once every handle
/// for a listener has been dropped, the closure is freed and pruned
/// lazily on the next event.
pub struct ListenerHandle {
    // Kept solely to keep the listener alive while the caller holds the
    // handle.
    _keepalive: ListenerKeepalive,
}

#[allow(dead_code)]
enum ListenerKeepalive {
    Value(Arc<ValueListener>),
    Status(Arc<StatusListener>),
}

/// Read-side surface of an animation. Implemented by [`AnimationController`]
/// (for f64) and by adapters like [`Tween`] / [`CurvedAnimation`].
///
/// [`super::AnimationSpec`] is the complete authored motion description;
/// `Animation<T>` is the live, push-driven typed value produced after a
/// controller installs a policy-resolved specification.
pub trait Animation<T>: Send + Sync + 'static {
    /// Current sampled value.
    fn value(&self) -> T;
    /// Current status.
    fn status(&self) -> AnimationStatus;
    /// Subscribe to value-change notifications. The closure is invoked
    /// on every frame where the underlying source advances.
    fn add_listener_boxed(&self, listener: Box<ValueListener>) -> ListenerHandle;
    /// Subscribe to status-change notifications. The closure is invoked
    /// only on `Dismissed`/`Forward`/`Reverse`/`Completed` transitions.
    fn add_status_listener_boxed(&self, listener: Box<StatusListener>) -> ListenerHandle;
}

/// Sugar layered on top of [`Animation`] so call sites can pass
/// closures directly without `Box::new`.
pub trait AnimationExt<T>: Animation<T> {
    /// Register a value-change listener.
    #[inline]
    fn add_listener<F: Fn() + Send + Sync + 'static>(&self, f: F) -> ListenerHandle {
        self.add_listener_boxed(Box::new(f))
    }

    /// Register a status-change listener.
    #[inline]
    fn add_status_listener<F: Fn(AnimationStatus) + Send + Sync + 'static>(
        &self,
        f: F,
    ) -> ListenerHandle {
        self.add_status_listener_boxed(Box::new(f))
    }
}

impl<T, A> AnimationExt<T> for A where A: Animation<T> + ?Sized {}

#[derive(Default)]
struct ListenerRegistry {
    value: Vec<std::sync::Weak<ValueListener>>,
    status: Vec<std::sync::Weak<StatusListener>>,
}

impl ListenerRegistry {
    fn add_value(&mut self, listener: Arc<ValueListener>) {
        self.value.push(Arc::downgrade(&listener));
    }

    fn add_status(&mut self, listener: Arc<StatusListener>) {
        self.status.push(Arc::downgrade(&listener));
    }

    fn snapshot_value(&mut self) -> SmallVec<[Arc<ValueListener>; 4]> {
        // Count the upper bound of listeners that can still be upgraded while
        // this registry is locked, then reserve once. Without this pass a
        // large fanout grows the SmallVec geometrically (4→8→16→…), adding
        // several allocations to every animation frame. A strong count can
        // fall concurrently, so this may reserve slightly high, but a dead
        // weak reference cannot become live again and therefore cannot make
        // the count too small.
        let live_count = self
            .value
            .iter()
            .filter(|listener| listener.strong_count() > 0)
            .count();
        let mut live = SmallVec::with_capacity(live_count);
        self.value.retain(|w| {
            if let Some(arc) = w.upgrade() {
                live.push(arc);
                true
            } else {
                false
            }
        });
        live
    }

    fn snapshot_status(&mut self) -> SmallVec<[Arc<StatusListener>; 4]> {
        let live_count = self
            .status
            .iter()
            .filter(|listener| listener.strong_count() > 0)
            .count();
        let mut live = SmallVec::with_capacity(live_count);
        self.status.retain(|w| {
            if let Some(arc) = w.upgrade() {
                live.push(arc);
                true
            } else {
                false
            }
        });
        live
    }
}

struct ControllerState {
    value: f64,
    velocity: f64,
    status: AnimationStatus,
    status_generation: u64,
    active: Option<ActiveRun>,
    pending_completion: Option<oneshot::Sender<AnimationCompletion>>,
    lower: f64,
    upper: f64,
    listeners: ListenerRegistry,
}

struct ActiveRun {
    simulation: Box<dyn Simulation>,
    terminal_status: AnimationStatus,
    /// The run's clock origin: the target of its first firing. `None` until
    /// that firing, which therefore samples zero elapsed. A new run starts
    /// with `None` again (decision 7).
    epoch: Option<Instant>,
}

impl ControllerState {
    /// Take the in-flight completion sender and send `outcome` on it.
    /// No-op when no completion is pending.
    fn finish_pending(&mut self, outcome: AnimationCompletion) {
        if let Some(tx) = self.pending_completion.take() {
            let _ = tx.send(outcome);
        }
    }

    fn fire_listeners(&mut self) -> SmallVec<[Arc<ValueListener>; 4]> {
        self.listeners.snapshot_value()
    }

    fn fire_status(&mut self) -> SmallVec<[Arc<StatusListener>; 4]> {
        self.listeners.snapshot_status()
    }

    fn transition_status(&mut self, status: AnimationStatus) -> Option<StatusNotification> {
        if self.status == status {
            return None;
        }
        self.status = status;
        self.status_generation = self.status_generation.wrapping_add(1).max(1);
        Some((status, self.status_generation, self.fire_status()))
    }
}

struct ControllerShared {
    state: Mutex<ControllerState>,
    /// The controller's one frame registration, created by its first run and
    /// kept until the controller drops. Its closure holds only a `Weak` to
    /// this struct.
    ///
    /// Owners resume and pause it with the state lock held, right after the
    /// run change they make. These are lock-free atomic updates, and holding
    /// the lock orders them with every other thread's run changes, so a stale
    /// pause can never strand a newer run. The closure's own `Break` races
    /// only with owner resumes, and the registry lets a resume made during
    /// the call win (`RegistrationControl::finish_call`).
    registration: OnceLock<FrameRegistration>,
    scheduler: Arc<SchedulerBinding>,
    /// The lane and activity every run of this controller fires with. The
    /// value listeners mark nodes; the lane is the demand a firing adds
    /// (ADR-047 rule 2).
    lane: Lane,
    activity: Activity,
    /// The element named by the run that created the registration. Debug
    /// builds keep it to check that every later run names the same one;
    /// release builds do not carry it.
    #[cfg(debug_assertions)]
    marked: OnceLock<Option<ElementId>>,
}

impl ControllerShared {
    /// The controller's registration, created on first use. Never call it
    /// with the state lock held: `on_frame` takes the registry's lock and
    /// wakes the host.
    ///
    /// `target` is the element the registration marks on each firing and on
    /// entry to an Ambient policy rest state. Only the call that creates the
    /// registration uses it: the first run's target stays for the
    /// controller's lifetime. The element is a run argument, not a field, so
    /// the controllers that mark nothing (every `AnimatedField`) do not
    /// carry it in their allocation.
    fn registration(self: &Arc<Self>, target: Option<ElementId>) -> &FrameRegistration {
        // A later run that named another element (or none) would be ignored
        // without a trace, and the element it meant would never be marked.
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            *self.marked.get_or_init(|| target),
            target,
            "every run of a controller names the element its first run named"
        );
        self.registration.get_or_init(|| {
            let weak = Arc::downgrade(self);
            self.scheduler
                .on_frame(self.lane, self.activity, target, move |info: &FrameInfo| {
                    weak.upgrade().map_or(ControlFlow::Break, |inner| {
                        tick_controller(&inner, info.target)
                    })
                })
        })
    }

    /// Pause the registration: no run remains. Callers hold the state lock,
    /// as the `registration` field's doc explains. A controller that never
    /// ran has no registration to pause.
    fn pause_registration(&self) {
        if let Some(registration) = self.registration.get() {
            registration.pause();
        }
    }
}

/// Drives a `f64` value through a frame registration on a
/// [`SchedulerBinding`], invoking listeners every frame and emitting
/// [`AnimationStatus`] events on transitions.
///
/// The controller registers once, on its first run, and keeps that
/// registration until its last clone drops: runs resume it and stops pause
/// it (see the module docs).
///
/// The controller is cheap to clone — all clones share the same animation
/// state via an internal `Arc`. Multiple call sites can subscribe to the
/// same controller without coordinating ownership.
#[derive(Clone)]
pub struct AnimationController {
    inner: Arc<ControllerShared>,
}

impl AnimationController {
    /// Build a controller bound to `scheduler` with bounds `[0, 1]`. Its runs
    /// fire on `lane` with `activity`. KUI v2 registrations name both, with no
    /// default (ADR-047 rule 2).
    #[must_use]
    pub fn new(scheduler: &Arc<SchedulerBinding>, lane: Lane, activity: Activity) -> Self {
        Self::with_bounds(scheduler, 0.0, 1.0, lane, activity)
    }

    /// Build a controller unbounded in both directions (`(-∞, +∞)`), for a
    /// physical quantity such as a scroll offset. This matches Flutter's
    /// `AnimationController.unbounded`. Drive it through
    /// [`Self::animate_to`], [`Self::animate_with`] and [`Self::set_value`].
    #[must_use]
    pub fn unbounded(scheduler: &Arc<SchedulerBinding>, lane: Lane, activity: Activity) -> Self {
        Self::with_bounds(scheduler, f64::NEG_INFINITY, f64::INFINITY, lane, activity)
    }

    /// Build a controller with explicit `[lower, upper]` bounds.
    #[must_use]
    pub fn with_bounds(
        scheduler: &Arc<SchedulerBinding>,
        lower: f64,
        upper: f64,
        lane: Lane,
        activity: Activity,
    ) -> Self {
        assert!(
            lower <= upper,
            "controller lower bound must not exceed upper bound"
        );
        let initial_value = if lower.is_finite() { lower } else { 0.0 };
        let shared = Arc::new(ControllerShared {
            state: Mutex::new(ControllerState {
                value: initial_value,
                velocity: 0.0,
                status: AnimationStatus::Dismissed,
                status_generation: 0,
                active: None,
                pending_completion: None,
                lower,
                upper,
                listeners: ListenerRegistry::default(),
            }),
            registration: OnceLock::new(),
            scheduler: Arc::clone(scheduler),
            lane,
            activity,
            #[cfg(debug_assertions)]
            marked: OnceLock::new(),
        });
        Self { inner: shared }
    }

    /// Current sampled value.
    #[inline]
    pub fn value(&self) -> f64 {
        self.inner.state.lock().value
    }

    /// Velocity retained from the latest coherent simulation sample.
    #[inline]
    pub fn velocity(&self) -> f64 {
        self.inner.state.lock().velocity
    }

    /// Current status.
    #[inline]
    pub fn status(&self) -> AnimationStatus {
        self.inner.state.lock().status
    }

    /// Lower bound configured at construction.
    #[inline]
    pub fn lower(&self) -> f64 {
        self.inner.state.lock().lower
    }

    /// Upper bound configured at construction.
    #[inline]
    pub fn upper(&self) -> f64 {
        self.inner.state.lock().upper
    }

    /// Snap the value without animating. Fires value listeners exactly
    /// once if `value` differs from the current. Stops any in-flight
    /// simulation and transitions status to `Dismissed` (if `value ==
    /// lower`), `Completed` (if `value == upper`), or leaves status
    /// unchanged for other values — matching Flutter's
    /// `AnimationController.value = …` setter behaviour.
    pub fn set_value(&self, value: f64) {
        assert!(value.is_finite(), "controller values must be finite");
        let (value_listeners, status_notification) = {
            let mut state = self.inner.state.lock();
            let value_changed = state.value != value;
            state.value = value;
            state.velocity = 0.0;
            state.active = None;
            self.inner.pause_registration();
            // Any in-flight `AnimationFuture` saw its animation
            // interrupted by the snap — resolve as cancelled, regardless
            // of whether `value` happens to land on a terminal.
            state.finish_pending(AnimationCompletion::Canceled);
            let terminal = if (value - state.lower).abs() < f64::EPSILON {
                Some(AnimationStatus::Dismissed)
            } else if (value - state.upper).abs() < f64::EPSILON {
                Some(AnimationStatus::Completed)
            } else {
                None
            };
            let status_notification =
                terminal.and_then(|terminal| state.transition_status(terminal));
            let value_listeners = if value_changed {
                state.fire_listeners()
            } else {
                SmallVec::new()
            };
            (value_listeners, status_notification)
        };
        for cb in value_listeners {
            cb();
        }
        dispatch_status_if_current(&self.inner, status_notification);
    }

    /// Compile and run a complete policy-resolved animation specification.
    pub fn animate_to(&self, target: f64, spec: ResolvedAnimationSpec) -> AnimationFuture {
        self.animate_to_marking(target, spec, None)
    }

    /// [`Self::animate_to`] for a controller whose registration marks
    /// `element` on each firing and on entry to an Ambient policy rest state.
    /// The element can then paint its rest state without a value-change
    /// listener. Start every run of such a controller through this method
    /// with the same element: the registration is created by the first run
    /// and keeps that run's element.
    pub(crate) fn animate_to_targeted(
        &self,
        target: f64,
        spec: ResolvedAnimationSpec,
        element: ElementId,
    ) -> AnimationFuture {
        self.animate_to_marking(target, spec, Some(element))
    }

    fn animate_to_marking(
        &self,
        target: f64,
        spec: ResolvedAnimationSpec,
        element: Option<ElementId>,
    ) -> AnimationFuture {
        let (current, velocity) = {
            let state = self.inner.state.lock();
            (state.value, state.velocity)
        };
        let timeline = CompiledTimeline::compile(&spec, current, target, velocity);
        let initial = timeline.initial_status();
        let terminal = timeline
            .terminal_status()
            .unwrap_or_else(|| terminal_status(initial));
        self.install_simulation(Box::new(timeline), initial, terminal, element)
    }

    /// Install an arbitrary [`Simulation`] and start ticking it. The
    /// controller evaluates one coherent sample per tick and retains both
    /// value and velocity for lossless handoff to a later compiled spec.
    ///
    /// Use this for [`SpringSimulation`](crate::animation::SpringSimulation),
    /// [`FrictionSimulation`](crate::animation::FrictionSimulation),
    /// [`KeyframeSimulation`](crate::animation::KeyframeSimulation),
    /// or any custom physics.
    pub fn animate_with<S: Simulation>(&self, simulation: S) -> AnimationFuture {
        let sample = sample_simulation(&simulation, Duration::ZERO);
        let current = self.inner.state.lock().value;
        let initial = sample_direction(sample, current);
        self.install_sampled_simulation(
            Box::new(simulation),
            sample,
            initial,
            terminal_status(initial),
            None,
        )
    }

    /// Stop the animation in place, preserving the current value. Any
    /// in-flight [`AnimationFuture`] resolves with
    /// [`AnimationCompletion::Canceled`]. The status is left at its
    /// current value; if you want to record the stop as a terminal
    /// status, call [`Self::set_value`] with the current value
    /// afterward.
    pub fn stop(&self) {
        let mut state = self.inner.state.lock();
        state.active = None;
        state.velocity = 0.0;
        self.inner.pause_registration();
        state.finish_pending(AnimationCompletion::Canceled);
    }

    /// Whether the controller is currently producing frames.
    #[inline]
    pub fn is_animating(&self) -> bool {
        self.inner.state.lock().active.is_some()
    }

    /// Whether activity policy holds the registration. This reads its
    /// atomic rest flag without locking the animation state.
    pub(crate) fn is_resting(&self) -> bool {
        self.inner
            .registration
            .get()
            .is_some_and(FrameRegistration::is_resting)
    }

    /// Whether the controller's registration fires; `false` before its
    /// first run creates one.
    #[cfg(test)]
    fn registration_is_active(&self) -> bool {
        self.inner
            .registration
            .get()
            .is_some_and(FrameRegistration::is_active)
    }

    /// Returns the controller as an `Arc<dyn Animation<f64>>` for
    /// use with [`Tween::animate`] or [`CurvedAnimation::wrap`].
    pub fn animation(&self) -> Arc<dyn Animation<f64>> {
        Arc::clone(&self.inner) as Arc<dyn Animation<f64>>
    }

    /// Drive `tween` from this controller. Reads left-to-right —
    /// "controller drives tween" — matching Flutter's idiom at
    /// `packages/flutter/lib/src/animation/animation.dart:345-348`
    /// (`Animation<double>.drive(child)`). Functionally identical to
    /// `tween.animate(controller.animation())` but flips the call site
    /// to the more natural reading direction.
    pub fn drive<T>(&self, tween: Arc<Tween<T>>) -> Arc<dyn Animation<T>>
    where
        T: Animatable,
    {
        tween.animate(self.animation())
    }

    fn install_simulation(
        &self,
        simulation: Box<dyn Simulation>,
        initial_status: AnimationStatus,
        terminal_status: AnimationStatus,
        element: Option<ElementId>,
    ) -> AnimationFuture {
        let sample = sample_simulation(simulation.as_ref(), Duration::ZERO);
        self.install_sampled_simulation(
            simulation,
            sample,
            initial_status,
            terminal_status,
            element,
        )
    }

    fn install_sampled_simulation(
        &self,
        simulation: Box<dyn Simulation>,
        initial_sample: SimulationSample,
        initial_status: AnimationStatus,
        terminal_status: AnimationStatus,
        element: Option<ElementId>,
    ) -> AnimationFuture {
        let continuous = simulation.is_continuous();
        if initial_sample.finished {
            let (value_listeners, status_notification) = {
                let mut state = self.inner.state.lock();
                state.finish_pending(AnimationCompletion::Canceled);
                state.value = initial_sample.value;
                state.velocity = initial_sample.velocity;
                state.active = None;
                self.inner.pause_registration();
                let status_notification = state.transition_status(terminal_status);
                (state.fire_listeners(), status_notification)
            };
            for cb in value_listeners {
                cb();
            }
            dispatch_status_if_current(&self.inner, status_notification);
            return AnimationFuture::immediate(AnimationCompletion::Completed);
        }

        // Before the state lock: the first run creates the registration.
        let registration = self.inner.registration(element);
        let (tx, rx) = oneshot::channel();
        let status_notification = {
            let mut state = self.inner.state.lock();
            state.finish_pending(AnimationCompletion::Canceled);
            state.value = initial_sample.value;
            state.velocity = initial_sample.velocity;
            state.active = Some(ActiveRun {
                simulation,
                terminal_status,
                epoch: None,
            });
            state.pending_completion = Some(tx);
            // Still under the state lock: a stop or a terminal firing that
            // follows this run's install also follows its resume, so it
            // leaves the registration paused, never active with no run.
            registration.set_endless(continuous);
            registration.resume();
            state.transition_status(initial_status)
        };
        dispatch_status_if_current(&self.inner, status_notification);
        AnimationFuture { rx }
    }
}

/// One firing of a controller's registration: sample the run active now at
/// `target`, the frame's presentation time (charter §4.3, decision 7), and
/// notify listeners.
///
/// Returns `Break` when no run is active, or when the sample is terminal and
/// no listener started another run; otherwise `Continue`. An owner's resume
/// during this call wins over the `Break` (`RegistrationControl::finish_call`).
fn tick_controller(inner: &ControllerShared, target: Instant) -> ControlFlow {
    let (terminal, value_listeners, status_notification) = {
        let mut state = inner.state.lock();
        let Some(run) = state.active.as_mut() else {
            return ControlFlow::Break;
        };
        // The run's first firing anchors its epoch, so that firing samples
        // zero elapsed, as the ticker's lazy epoch did.
        let epoch = *run.epoch.get_or_insert(target);
        let sample = sample_simulation(
            run.simulation.as_ref(),
            target.saturating_duration_since(epoch),
        );
        let terminal = sample.finished.then_some(run.terminal_status);
        let value_changed = sample.value != state.value;
        state.value = sample.value;
        state.velocity = sample.velocity;

        let status_notification = if let Some(status) = terminal {
            state.active = None;
            state.finish_pending(AnimationCompletion::Completed);
            state.transition_status(status)
        } else {
            None
        };

        let value_listeners = if value_changed || terminal.is_some() {
            state.fire_listeners()
        } else {
            SmallVec::new()
        };
        (terminal, value_listeners, status_notification)
    };

    for cb in value_listeners {
        cb();
    }
    if terminal.is_none() {
        return ControlFlow::Continue;
    }
    dispatch_status_if_current(inner, status_notification);
    // A listener may have started the next leg (a looping `PulseOpacity`).
    // Its resume already re-armed the registration during this call;
    // `Continue` keeps it firing without relying on that override.
    if inner.state.lock().active.is_some() {
        ControlFlow::Continue
    } else {
        ControlFlow::Break
    }
}

fn dispatch_status_if_current(inner: &ControllerShared, notification: Option<StatusNotification>) {
    let Some((status, generation, listeners)) = notification else {
        return;
    };
    let state = inner.state.lock();
    if state.status_generation != generation || state.status != status {
        return;
    }
    drop(state);
    for callback in listeners {
        callback(status);
    }
}

fn sample_simulation(simulation: &dyn Simulation, elapsed: Duration) -> SimulationSample {
    crate::metrics::metrics().inc_simulation_eval();
    simulation.sample(elapsed)
}

fn sample_direction(sample: SimulationSample, current: f64) -> AnimationStatus {
    if sample.velocity < 0.0 || (sample.velocity == 0.0 && sample.value < current) {
        AnimationStatus::Reverse
    } else {
        AnimationStatus::Forward
    }
}

fn terminal_status(initial: AnimationStatus) -> AnimationStatus {
    match initial {
        AnimationStatus::Forward => AnimationStatus::Completed,
        AnimationStatus::Reverse => AnimationStatus::Dismissed,
        AnimationStatus::Dismissed | AnimationStatus::Completed => initial,
    }
}

impl Animation<f64> for AnimationController {
    fn value(&self) -> f64 {
        self.inner.value()
    }

    fn status(&self) -> AnimationStatus {
        self.inner.status()
    }

    fn add_listener_boxed(&self, listener: Box<ValueListener>) -> ListenerHandle {
        self.inner.add_listener_boxed(listener)
    }

    fn add_status_listener_boxed(&self, listener: Box<StatusListener>) -> ListenerHandle {
        self.inner.add_status_listener_boxed(listener)
    }
}

impl Animation<f64> for ControllerShared {
    fn value(&self) -> f64 {
        self.state.lock().value
    }

    fn status(&self) -> AnimationStatus {
        self.state.lock().status
    }

    fn add_listener_boxed(&self, listener: Box<ValueListener>) -> ListenerHandle {
        let arc: Arc<ValueListener> = Arc::from(listener);
        self.state.lock().listeners.add_value(Arc::clone(&arc));
        ListenerHandle {
            _keepalive: ListenerKeepalive::Value(arc),
        }
    }

    fn add_status_listener_boxed(&self, listener: Box<StatusListener>) -> ListenerHandle {
        let arc: Arc<StatusListener> = Arc::from(listener);
        self.state.lock().listeners.add_status(Arc::clone(&arc));
        ListenerHandle {
            _keepalive: ListenerKeepalive::Status(arc),
        }
    }
}

// ----------------------------------------------------------------------------
// Tween<T>

/// Mutable linear interpolation between two endpoints driven by an
/// [`Animation<f64>`].
///
/// `Tween` is the building block for fanning a single progress source
/// out to typed values (opacity, colour, geometry). The output values
/// track the parent's listeners — subscribing to a tween's animation
/// implicitly subscribes to the parent.
///
/// The parent commonly drives a normalized value, but sampling deliberately
/// extrapolates outside `[0, 1]` so spring, elastic, back, and keyframe
/// overshoot reaches the typed value.
///
/// ## Retargeting
///
/// `begin` and `end` live behind a `Mutex` so an element can retarget
/// mid-flight without re-creating the tween, the animation, or its
/// listener subscriptions. The typical pattern when an
/// `AnimatedSizeElement`'s child re-measures during layout:
///
/// ```ignore
/// // Element holds: tween: Arc<Tween<Size>>, anim: Arc<dyn Animation<Size>>,
/// // and a policy-resolved AnimationSpec for the layout channel.
/// // Subscription installed once in on_mount via ctx.observe(anim, Lane::Layout).
/// let intrinsic = self.child.layout(proposal, ctx);
/// if intrinsic != self.anim.value() {
///     self.tween.retarget(self.anim.value(), intrinsic);
///     self.controller.set_value(0.0);
///     self.controller.animate_to(1.0, self.resolved_animation.clone());
/// }
/// ```
///
/// The returned [`Animation<T>`] from [`Self::animate`] holds an
/// `Arc<Tween<T>>` internally — the consumer's `Arc<Tween<T>>` and
/// the animation's both point at the same inner state, so mutations on
/// either are visible to the other.
#[derive(Debug)]
pub struct Tween<T: Animatable> {
    endpoints: Mutex<TweenEndpoints<T>>,
}

#[derive(Debug)]
struct TweenEndpoints<T> {
    begin: T,
    end: T,
}

impl<T: Animatable> Tween<T> {
    /// Construct a tween with the given endpoints. Wrap in an
    /// [`Arc`] before calling [`Self::animate`] if the caller needs to
    /// retarget after the animation is produced.
    #[inline]
    pub const fn new(begin: T, end: T) -> Self {
        Self {
            endpoints: Mutex::new(TweenEndpoints { begin, end }),
        }
    }

    /// Replace the `begin` endpoint. The change is visible immediately
    /// to any [`Animation<T>`] previously produced by
    /// [`Self::animate`] — listeners are NOT fired by this call alone
    /// (consumers typically pair it with an `AnimationController`
    /// retarget that drives the parent forward and fires listeners on
    /// the next tick).
    #[inline]
    pub fn set_begin(&self, value: T) {
        self.endpoints.lock().begin = value;
    }

    /// Replace the `end` endpoint. See [`Self::set_begin`] for
    /// listener-notification semantics.
    #[inline]
    pub fn set_end(&self, value: T) {
        self.endpoints.lock().end = value;
    }

    /// Replace both endpoints in one call. The default for mid-flight
    /// retargeting (`tween.retarget(current_value, new_target)`).
    #[inline]
    pub fn retarget(&self, begin: T, end: T) {
        *self.endpoints.lock() = TweenEndpoints { begin, end };
    }

    /// Snapshot the current `begin` endpoint.
    #[inline]
    pub fn begin(&self) -> T {
        self.endpoints.lock().begin.clone()
    }

    /// Snapshot the current `end` endpoint.
    #[inline]
    pub fn end(&self) -> T {
        self.endpoints.lock().end.clone()
    }

    /// Sample the tween directly at parent progress `t`. Progress is not
    /// clamped. Takes one coherent endpoint snapshot under one mutex.
    pub fn lerp(&self, t: f64) -> T {
        crate::metrics::metrics().inc_tween_sample();
        let endpoints = self.endpoints.lock();
        #[allow(clippy::cast_possible_truncation)]
        let progress = t as f32;
        endpoints.begin.interpolate(&endpoints.end, progress)
    }

    /// Drive this tween from `parent`, producing an
    /// `Animation<T>` whose `value()` evaluates `lerp(parent
    /// progress)` against the tween's current begin/end on every call.
    /// Listeners delegate to `parent` and fire on every parent advance.
    ///
    /// The returned animation holds an `Arc<Tween<T>>` clone, so
    /// mutating the tween after `animate` is visible to the animation
    /// immediately.
    pub fn animate(self: Arc<Self>, parent: Arc<dyn Animation<f64>>) -> Arc<dyn Animation<T>> {
        Arc::new(TweenAnimation {
            parent,
            tween: self,
        })
    }
}

struct TweenAnimation<T: Animatable> {
    parent: Arc<dyn Animation<f64>>,
    tween: Arc<Tween<T>>,
}

impl<T: Animatable> Animation<T> for TweenAnimation<T> {
    fn value(&self) -> T {
        self.tween.lerp(self.parent.value())
    }

    fn status(&self) -> AnimationStatus {
        self.parent.status()
    }

    fn add_listener_boxed(&self, listener: Box<ValueListener>) -> ListenerHandle {
        self.parent.add_listener_boxed(listener)
    }

    fn add_status_listener_boxed(&self, listener: Box<StatusListener>) -> ListenerHandle {
        self.parent.add_status_listener_boxed(listener)
    }
}

// ----------------------------------------------------------------------------
// CurvedAnimation

/// Wraps a parent `Animation<f64>` in a [`Curve`] so the consumer
/// sees a curved 0..1 progress while the parent advances linearly.
///
/// This is the standard way to layer additional easing on top of an
/// `AnimationController` whose own simulation is linear.
pub struct CurvedAnimation {
    parent: Arc<dyn Animation<f64>>,
    curve: Curve,
}

impl CurvedAnimation {
    /// Wrap `parent` so consumers see `curve(parent.value())`. The
    /// returned animation delegates listeners to `parent`; the only
    /// thing it overrides is `value()`, which curves the parent's
    /// linear progress.
    ///
    /// Named `wrap` rather than `new` because the return type is a
    /// trait object — the consumer never holds a concrete
    /// `CurvedAnimation`, only the `Arc<dyn Animation<f64>>` for
    /// composition into a `Tween<T>` or for direct subscription.
    #[inline]
    pub fn wrap(parent: Arc<dyn Animation<f64>>, curve: Curve) -> Arc<dyn Animation<f64>> {
        Arc::new(Self { parent, curve })
    }
}

impl Animation<f64> for CurvedAnimation {
    fn value(&self) -> f64 {
        self.curve.sample(self.parent.value())
    }

    fn status(&self) -> AnimationStatus {
        self.parent.status()
    }

    fn add_listener_boxed(&self, listener: Box<ValueListener>) -> ListenerHandle {
        self.parent.add_listener_boxed(listener)
    }

    fn add_status_listener_boxed(&self, listener: Box<StatusListener>) -> ListenerHandle {
        self.parent.add_status_listener_boxed(listener)
    }
}

// ----------------------------------------------------------------------------
// AlwaysStoppedAnimation<T>

/// An [`Animation<T>`] that never changes value, status, or fires
/// listeners. Useful for composition (feeding a constant into an
/// animation consumer), tests, and "off" states.
///
/// Mirrors Flutter's `AlwaysStoppedAnimation<T>` at
/// `packages/flutter/lib/src/animation/animations.dart:91-123`, with
/// one deliberate divergence: Flutter reports `AnimationStatus.forward`
/// (a documented quirk), which makes every `is_animating()` consumer
/// treat the constant as a forever-running animation. KUI reports
/// [`AnimationStatus::Dismissed`] — terminal, value at rest (audit J3).
#[derive(Debug, Clone)]
pub struct AlwaysStoppedAnimation<T> {
    value: T,
}

impl<T: Clone + Send + Sync + 'static> AlwaysStoppedAnimation<T> {
    /// Build a constant animation reporting `value` forever.
    #[inline]
    pub const fn new(value: T) -> Self {
        Self { value }
    }
}

impl<T: Clone + Send + Sync + 'static> Animation<T> for AlwaysStoppedAnimation<T> {
    fn value(&self) -> T {
        self.value.clone()
    }
    fn status(&self) -> AnimationStatus {
        AnimationStatus::Dismissed
    }
    fn add_listener_boxed(&self, _listener: Box<ValueListener>) -> ListenerHandle {
        ListenerHandle {
            _keepalive: ListenerKeepalive::Value(Arc::new(|| {})),
        }
    }
    fn add_status_listener_boxed(&self, _listener: Box<StatusListener>) -> ListenerHandle {
        ListenerHandle {
            _keepalive: ListenerKeepalive::Status(Arc::new(|_| {})),
        }
    }
}

// ----------------------------------------------------------------------------
// ReverseAnimation

/// Wraps an `Animation<f64>` and returns `1.0 - parent.value()`, with
/// the status inverted (`Forward`↔`Reverse`, `Completed`↔`Dismissed`).
///
/// Mirrors Flutter's `ReverseAnimation` at
/// `packages/flutter/lib/src/animation/animations.dart:273-326`.
pub struct ReverseAnimation {
    parent: Arc<dyn Animation<f64>>,
}

impl ReverseAnimation {
    /// Wrap `parent` so consumers see the reversed progress.
    #[inline]
    pub fn wrap(parent: Arc<dyn Animation<f64>>) -> Arc<dyn Animation<f64>> {
        Arc::new(Self { parent })
    }
}

impl Animation<f64> for ReverseAnimation {
    fn value(&self) -> f64 {
        1.0 - self.parent.value()
    }
    fn status(&self) -> AnimationStatus {
        match self.parent.status() {
            AnimationStatus::Forward => AnimationStatus::Reverse,
            AnimationStatus::Reverse => AnimationStatus::Forward,
            AnimationStatus::Completed => AnimationStatus::Dismissed,
            AnimationStatus::Dismissed => AnimationStatus::Completed,
        }
    }
    fn add_listener_boxed(&self, listener: Box<ValueListener>) -> ListenerHandle {
        self.parent.add_listener_boxed(listener)
    }
    fn add_status_listener_boxed(&self, listener: Box<StatusListener>) -> ListenerHandle {
        self.parent.add_status_listener_boxed(listener)
    }
}

#[cfg(test)]
#[path = "controller/tests.rs"]
mod tests;
