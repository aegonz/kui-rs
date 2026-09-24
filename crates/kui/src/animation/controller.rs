//! Flutter-style `AnimationController` and `Animation<T>` surface.
//!
//! [`AnimationController`] drives a `f64` value through a [`Ticker`]
//! registered with a [`SchedulerBinding`], evaluating a [`Simulation`] at each frame and
//! firing value + status listeners. It is the canonical animation
//! primitive — every higher-level shape ([`Tween<T>`],
//! [`CurvedAnimation`], and implicit-animation helpers) is a
//! consumer of `Animation<f64>` produced by a controller.
//!
//! ## Simulation-driven shape
//!
//! The controller does not know about curves or durations directly. It
//! installs a `Box<dyn Simulation>` and, on each tick, evaluates one coherent
//! `SimulationSample`, caches its value and velocity, and uses its `finished`
//! flag to decide when to transition status and stop the ticker. This matches
//! Flutter's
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
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use parking_lot::Mutex;
use smallvec::SmallVec;
use tokio::sync::oneshot;

use super::{
    Animatable, CompiledTimeline, Curve, ResolvedAnimationSpec, Simulation, SimulationSample,
};
use crate::scheduler::{SchedulerBinding, Ticker, TickerProvider};

/// How an animation triggered by [`AnimationController::animate_to`] or
/// [`AnimationController::animate_with`] concluded.
///
/// Mirrors Flutter's `TickerFuture` resolve-or-cancel split. Dropping the
/// returned [`AnimationFuture`] without awaiting it is fine — the
/// animation still drives via the controller's internal ticker.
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

#[cfg(test)]
type BeforeTickerPublishHook = dyn Fn(u64) + Send + Sync;
#[cfg(test)]
type AfterTickerSlotCheckHook = dyn Fn() + Send + Sync;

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
    next_run_id: u64,
    lower: f64,
    upper: f64,
    listeners: ListenerRegistry,
}

struct ActiveRun {
    id: u64,
    simulation: Box<dyn Simulation>,
    terminal_status: AnimationStatus,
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

    #[cfg(test)]
    fn active_run_id(&self) -> Option<u64> {
        self.active.as_ref().map(|run| run.id)
    }
}

struct RunTicker {
    run_id: u64,
    ticker: Ticker,
}

struct ControllerShared {
    state: Mutex<ControllerState>,
    ticker: Mutex<Option<RunTicker>>,
    scheduler: Arc<SchedulerBinding>,
    /// Whether the ticker created by this controller should schedule a
    /// layout pass each frame. Defaults to `true` (safe choice for
    /// geometry-affecting animations).
    schedules_layout: bool,
    #[cfg(test)]
    before_ticker_publish: Mutex<Option<Arc<BeforeTickerPublishHook>>>,
    #[cfg(test)]
    after_ticker_slot_check: Mutex<Option<Arc<AfterTickerSlotCheckHook>>>,
}

/// Drives a `f64` value through a [`Ticker`], invoking listeners every
/// frame and emitting [`AnimationStatus`] events on transitions.
///
/// The controller is cheap to clone — all clones share the same animation
/// state via an internal `Arc`. Multiple call sites can subscribe to the
/// same controller without coordinating ownership.
#[derive(Clone)]
pub struct AnimationController {
    inner: Arc<ControllerShared>,
}

impl AnimationController {
    /// Build a controller bound to `scheduler` with bounds `[0, 1]`.
    #[must_use]
    pub fn new(scheduler: &Arc<SchedulerBinding>) -> Self {
        Self::with_options(scheduler, 0.0, 1.0, true)
    }

    /// Build a controller with explicit `[lower, upper]` bounds.
    #[must_use]
    pub fn with_bounds(scheduler: &Arc<SchedulerBinding>, lower: f64, upper: f64) -> Self {
        Self::with_options(scheduler, lower, upper, true)
    }

    /// Build a controller with no bounds (`(-∞, +∞)`), suitable for
    /// driving a physical quantity like a scroll offset that can travel
    /// arbitrarily far from zero. Matches Flutter's
    /// `AnimationController.unbounded(vsync: vsync)`
    /// (`animation_controller.dart`).
    ///
    /// Consumers drive unbounded controllers through [`Self::animate_to`],
    /// [`Self::animate_with`], and [`Self::set_value`].
    #[must_use]
    pub fn unbounded(scheduler: &Arc<SchedulerBinding>) -> Self {
        Self::with_options(scheduler, f64::NEG_INFINITY, f64::INFINITY, true)
    }

    /// Fully-specified constructor. Prefer one of the named variants
    /// above for clarity at call sites.
    ///
    /// `schedules_layout = false` is appropriate for render-only
    /// animations (opacity, colour) — the binding can then skip the
    /// layout pass on frames where no layout-scheduling ticker fired.
    #[must_use]
    pub fn with_options(
        scheduler: &Arc<SchedulerBinding>,
        lower: f64,
        upper: f64,
        schedules_layout: bool,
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
                next_run_id: 1,
                lower,
                upper,
                listeners: ListenerRegistry::default(),
            }),
            ticker: Mutex::new(None),
            scheduler: Arc::clone(scheduler),
            schedules_layout,
            #[cfg(test)]
            before_ticker_publish: Mutex::new(None),
            #[cfg(test)]
            after_ticker_slot_check: Mutex::new(None),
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
        let (mut canceled_ticker, value_listeners, status_notification) = {
            let mut state = self.inner.state.lock();
            let canceled_ticker = self.take_ticker_for_active_run(&state);
            let value_changed = state.value != value;
            state.value = value;
            state.velocity = 0.0;
            state.active = None;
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
            (canceled_ticker, value_listeners, status_notification)
        };
        if let Some(run_ticker) = canceled_ticker.as_mut() {
            run_ticker.ticker.stop();
        }
        for cb in value_listeners {
            cb();
        }
        dispatch_status_if_current(&self.inner, status_notification);
    }

    /// Compile and run a complete policy-resolved animation specification.
    pub fn animate_to(&self, target: f64, spec: ResolvedAnimationSpec) -> AnimationFuture {
        let (current, velocity) = {
            let state = self.inner.state.lock();
            (state.value, state.velocity)
        };
        let timeline = CompiledTimeline::compile(&spec, current, target, velocity);
        let initial = timeline.initial_status();
        let terminal = timeline
            .terminal_status()
            .unwrap_or_else(|| terminal_status(initial));
        self.install_simulation(Box::new(timeline), initial, terminal)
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
        )
    }

    /// Stop the animation in place, preserving the current value. Any
    /// in-flight [`AnimationFuture`] resolves with
    /// [`AnimationCompletion::Canceled`]. The status is left at its
    /// current value; if you want to record the stop as a terminal
    /// status, call [`Self::set_value`] with the current value
    /// afterward.
    pub fn stop(&self) {
        let mut canceled_ticker = {
            let mut state = self.inner.state.lock();
            let canceled_ticker = self.take_ticker_for_active_run(&state);
            state.active = None;
            state.velocity = 0.0;
            state.finish_pending(AnimationCompletion::Canceled);
            canceled_ticker
        };
        if let Some(run_ticker) = canceled_ticker.as_mut() {
            run_ticker.ticker.stop();
        }
    }

    /// Whether the controller is currently producing frames.
    #[inline]
    pub fn is_animating(&self) -> bool {
        self.inner.state.lock().active.is_some()
    }

    #[cfg(test)]
    fn set_before_ticker_publish_hook(&self, hook: Option<Arc<BeforeTickerPublishHook>>) {
        *self.inner.before_ticker_publish.lock() = hook;
    }

    #[cfg(test)]
    fn set_after_ticker_slot_check_hook(&self, hook: Option<Arc<AfterTickerSlotCheckHook>>) {
        *self.inner.after_ticker_slot_check.lock() = hook;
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
    ) -> AnimationFuture {
        let sample = sample_simulation(simulation.as_ref(), Duration::ZERO);
        self.install_sampled_simulation(simulation, sample, initial_status, terminal_status)
    }

    fn install_sampled_simulation(
        &self,
        simulation: Box<dyn Simulation>,
        initial_sample: SimulationSample,
        initial_status: AnimationStatus,
        terminal_status: AnimationStatus,
    ) -> AnimationFuture {
        let continuous = simulation.is_continuous();
        if initial_sample.finished {
            let (mut canceled_ticker, value_listeners, status_notification) = {
                let mut state = self.inner.state.lock();
                let canceled_ticker = self.take_ticker_for_active_run(&state);
                state.finish_pending(AnimationCompletion::Canceled);
                state.value = initial_sample.value;
                state.velocity = initial_sample.velocity;
                state.active = None;
                let status_notification = state.transition_status(terminal_status);
                (canceled_ticker, state.fire_listeners(), status_notification)
            };
            if let Some(run_ticker) = canceled_ticker.as_mut() {
                run_ticker.ticker.stop();
            }
            for cb in value_listeners {
                cb();
            }
            dispatch_status_if_current(&self.inner, status_notification);
            return AnimationFuture::immediate(AnimationCompletion::Completed);
        }

        let (tx, rx) = oneshot::channel();
        let (mut canceled_ticker, run_id, status_notification) = {
            let mut state = self.inner.state.lock();
            let canceled_ticker = self.take_ticker_for_active_run(&state);
            state.finish_pending(AnimationCompletion::Canceled);
            let run_id = state.next_run_id;
            state.next_run_id = state.next_run_id.wrapping_add(1).max(1);
            state.value = initial_sample.value;
            state.velocity = initial_sample.velocity;
            state.active = Some(ActiveRun {
                id: run_id,
                simulation,
                terminal_status,
            });
            state.pending_completion = Some(tx);
            let status_notification = state.transition_status(initial_status);
            (canceled_ticker, run_id, status_notification)
        };
        if let Some(run_ticker) = canceled_ticker.as_mut() {
            run_ticker.ticker.stop();
        }

        let weak = Arc::downgrade(&self.inner);
        let callback: Box<dyn FnMut(Duration) + Send> = Box::new(move |elapsed| {
            if let Some(inner) = weak.upgrade() {
                tick_controller(&inner, run_id, elapsed);
            }
        });
        #[cfg(test)]
        if let Some(hook) = { self.inner.before_ticker_publish.lock().clone() } {
            hook(run_id);
        }
        let ticker = self
            .inner
            .scheduler
            .new_ticker(callback)
            .schedules_layout(self.inner.schedules_layout)
            .is_continuous(continuous)
            .label("AnimationController")
            .start();
        let mut candidate = Some(RunTicker { run_id, ticker });
        {
            let state = self.inner.state.lock();
            if state.active.as_ref().is_some_and(|run| run.id == run_id) {
                *self.inner.ticker.lock() = candidate.take();
            }
        }
        drop(candidate);
        dispatch_status_if_current(&self.inner, status_notification);
        AnimationFuture { rx }
    }

    /// Remove the ticker owned by `state.active` while the caller holds the
    /// state lock. Every path that jointly changes run state and ticker
    /// ownership follows this state → ticker order, matching publication.
    fn take_ticker_for_active_run(&self, state: &ControllerState) -> Option<RunTicker> {
        let active_run_id = state.active.as_ref().map(|run| run.id);
        let removed = {
            let mut ticker = self.inner.ticker.lock();
            if ticker
                .as_ref()
                .is_some_and(|ticker| Some(ticker.run_id) == active_run_id)
            {
                ticker.take()
            } else {
                None
            }
        };
        #[cfg(test)]
        if let Some(hook) = { self.inner.after_ticker_slot_check.lock().clone() } {
            hook();
        }
        removed
    }
}

fn tick_controller(inner: &Arc<ControllerShared>, run_id: u64, elapsed: Duration) {
    let (terminal, value_listeners, status_notification) = {
        let mut state = inner.state.lock();
        let sample = {
            let Some(run) = state.active.as_ref().filter(|run| run.id == run_id) else {
                return;
            };
            sample_simulation(run.simulation.as_ref(), elapsed)
        };
        let value_changed = sample.value != state.value;
        state.value = sample.value;
        state.velocity = sample.velocity;

        let (terminal, status_notification) = if sample.finished {
            let status = state
                .active
                .as_ref()
                .expect("sampled active run still exists")
                .terminal_status;
            state.active = None;
            state.finish_pending(AnimationCompletion::Completed);
            (Some(status), state.transition_status(status))
        } else {
            (None, None)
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
    if terminal.is_some() {
        dispatch_status_if_current(inner, status_notification);
        // Self-stop the finished ticker — but only if a status listener
        // didn't re-entrantly start a new leg. `install_simulation`
        // already stopped this (finished) ticker and installed the new
        // one into the slot, so blindly taking the slot here would stop
        // the *new* ticker and freeze looping/chained animations (e.g.
        // `PulseOpacity`). A live simulation after the callbacks means a
        // restart happened — leave its ticker running.
        let mut ticker_slot = inner.ticker.lock();
        if ticker_slot
            .as_ref()
            .is_some_and(|ticker| ticker.run_id == run_id)
            && let Some(mut ticker) = ticker_slot.take()
        {
            ticker.ticker.stop();
        }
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
/// // Subscription installed once in on_mount via ctx.observe_animation.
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
/// `AnimatedBuilder`-style consumer), tests, and "off" states.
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

// ----------------------------------------------------------------------------
// ProxyAnimation

/// An `Animation<f64>` whose parent can be swapped after construction.
/// Reads `value` / `status` from the current parent, or returns
/// sentinels (`0.0`, `Dismissed`) when no parent is set.
///
/// Listeners attached to the proxy are forwarded to the current
/// parent; on parent swap, the proxy unsubscribes from the previous
/// parent and re-subscribes to the new one so existing handles
/// continue to fire.
///
/// Mirrors Flutter's `ProxyAnimation` at
/// `packages/flutter/lib/src/animation/animations.dart:174-256`.
pub struct ProxyAnimation {
    state: Mutex<ProxyState>,
}

struct ProxyState {
    parent: Option<Arc<dyn Animation<f64>>>,
    /// Listeners registered against the proxy. When the parent
    /// changes, each listener is re-subscribed against the new parent
    /// so the keepalive `Arc<ValueListener>` is replaced with a fresh
    /// subscription handle from the new parent.
    value_listeners: Vec<std::sync::Weak<ValueListener>>,
    status_listeners: Vec<std::sync::Weak<StatusListener>>,
    /// Per-parent subscription tokens — dropping unregisters from the
    /// previous parent. One handle per registered listener.
    value_subscriptions: Vec<ListenerHandle>,
    status_subscriptions: Vec<ListenerHandle>,
}

impl ProxyAnimation {
    /// Build an empty proxy with no parent. Reads return `0.0` and
    /// `Dismissed` until [`Self::set_parent`] is called.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ProxyState {
                parent: None,
                value_listeners: Vec::new(),
                status_listeners: Vec::new(),
                value_subscriptions: Vec::new(),
                status_subscriptions: Vec::new(),
            }),
        }
    }

    /// Replace the proxy's parent. Existing listeners stay registered
    /// against the proxy; their underlying subscriptions are re-routed
    /// to the new parent transparently.
    pub fn set_parent(&self, parent: Option<Arc<dyn Animation<f64>>>) {
        let mut state = self.state.lock();
        state.parent = parent;
        // Drop subscriptions to the previous parent.
        state.value_subscriptions.clear();
        state.status_subscriptions.clear();
        if let Some(p) = state.parent.clone() {
            // Re-subscribe live listeners against the new parent.
            let live_value: Vec<Arc<ValueListener>> = state
                .value_listeners
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .collect();
            for listener in live_value {
                state
                    .value_subscriptions
                    .push(p.add_listener_boxed(Box::new(move || listener())));
            }
            let live_status: Vec<Arc<StatusListener>> = state
                .status_listeners
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .collect();
            for listener in live_status {
                state
                    .status_subscriptions
                    .push(p.add_status_listener_boxed(Box::new(move |s| listener(s))));
            }
        }
    }
}

impl Default for ProxyAnimation {
    fn default() -> Self {
        Self::new()
    }
}

impl Animation<f64> for ProxyAnimation {
    fn value(&self) -> f64 {
        self.state.lock().parent.as_ref().map_or(0.0, |p| p.value())
    }
    fn status(&self) -> AnimationStatus {
        self.state
            .lock()
            .parent
            .as_ref()
            .map_or(AnimationStatus::Dismissed, |p| p.status())
    }
    fn add_listener_boxed(&self, listener: Box<ValueListener>) -> ListenerHandle {
        let arc: Arc<ValueListener> = Arc::from(listener);
        let mut state = self.state.lock();
        state.value_listeners.push(Arc::downgrade(&arc));
        if let Some(p) = state.parent.clone() {
            let listener_clone = Arc::clone(&arc);
            state
                .value_subscriptions
                .push(p.add_listener_boxed(Box::new(move || listener_clone())));
        }
        ListenerHandle {
            _keepalive: ListenerKeepalive::Value(arc),
        }
    }
    fn add_status_listener_boxed(&self, listener: Box<StatusListener>) -> ListenerHandle {
        let arc: Arc<StatusListener> = Arc::from(listener);
        let mut state = self.state.lock();
        state.status_listeners.push(Arc::downgrade(&arc));
        if let Some(p) = state.parent.clone() {
            let listener_clone = Arc::clone(&arc);
            state
                .status_subscriptions
                .push(p.add_status_listener_boxed(Box::new(move |s| listener_clone(s))));
        }
        ListenerHandle {
            _keepalive: ListenerKeepalive::Status(arc),
        }
    }
}

#[cfg(test)]
#[path = "controller/tests.rs"]
mod tests;
