//! Kinetic / momentum scroll physics.
//!
//! Captures release velocity from a touch / trackpad / wheel gesture and
//! plays out a decelerating coast via [`AnimationController`]-driven
//! simulations. Designed so scroll surfaces ([`ScrollViewElement`],
//! [`VirtualGridElement`](crate::composites::VirtualGridElement)) can share
//! the same state machine.
//!
//! # Push-based, controller-driven
//!
//! Per-axis motion is owned by one persistent [`AnimationController`]. Raw
//! fling decay installs a [`FrictionSimulation`] through `animate_with`;
//! rubber-band, smooth-wheel, and programmatic commands compile their complete
//! policy-resolved [`AnimationSpec`] through `animate_to`. Each controller's
//! value-change listener writes
//! the new offset into a shared cell. The controller and surface momentum
//! tickers already schedule layout, so the scroll surface reads the cell at
//! the top of that layout pass via [`MomentumState::take_offset_updates`]
//! without also forcing a redundant view-factory recompose. Terminal status
//! listeners mark the host dirty when motion settles.
//!
//! This mirrors Flutter's `BallisticScrollActivity` (in `scroll_activity.dart`):
//! `AnimationController.unbounded(vsync: vsync)..addListener(_tick)..animateWith(simulation)`,
//! where `_tick` writes `controller.value` through `delegate.setPixels`.
//!
//! # macOS trackpad inertia
//!
//! On macOS, AppKit can emit phase-less pixel scroll samples after the
//! stateful trackpad gesture ends — this is the OS-driven momentum,
//! already physically tuned by the system. Synthesising decay on top of it
//! would double-decelerate and produce a visible discontinuity at finger
//! lift versus every other macOS app.
//!
//! Strategy: on `TouchPhase::Ended` for a precision-source gesture, briefly
//! wait ([`ScrollPhysics::os_inertia_window`]) to see whether a phase-less
//! pixel sample arrives. If it does, defer to the OS for the tail.
//! If not, kick our own decay from the captured velocity. This is a runtime
//! check (not a `cfg(target_os = "macos")`) so a future winit release that
//! adds OS momentum on Wayland is handled automatically, and so macOS
//! line-delta wheels — which AppKit does *not* synthesise inertia for — still
//! get framework-driven decay.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::animation::{
    AnimationChannel, AnimationController, AnimationExt, AnimationPolicy, AnimationSpec,
    AnimationStatus, Curve, FrictionSimulation, ListenerHandle, ResolvedAnimationSpec, Simulation,
    Spring,
};
use crate::input::{ScrollSource, TouchPhase};
use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;
use crate::scheduler::SchedulerBinding;

use super::scroll_view::ScrollOffset;

/// Configuration for a scroll surface's momentum behaviour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollPhysics {
    /// Whether framework-driven kinetic motion runs. When `false`, input
    /// deltas are applied directly and motion stops when the gesture ends.
    pub enabled: bool,
    /// Friction coefficient passed to [`FrictionSimulation`]. Higher values
    /// stop faster. Default `4.5` is in the iOS / Flutter neighbourhood.
    pub friction: f32,
    /// Minimum release velocity (px / s, per axis) required to start decay.
    /// Smaller flicks are dropped to avoid jittery micro-decay.
    pub min_fling_velocity: f32,
    /// Per-axis velocity cap (px / s). Prevents pathological flings (e.g.
    /// from a stuck timestamp) from coasting for ten seconds.
    pub max_velocity: f32,
    /// Sample window for the velocity tracker. Samples older than this are
    /// ignored when computing release velocity, so a slow tail does not kill
    /// a fast flick.
    pub velocity_window: Duration,
    /// Velocity threshold below which decay is considered settled. Passed
    /// to [`FrictionSimulation::with_epsilon`].
    pub settling_epsilon: f32,
    /// Window after `Ended` during which we wait for an OS-driven inertia
    /// tail before kicking our own decay. Applied to precision sources.
    pub os_inertia_window: Duration,
    /// Tween discrete [`ScrollSource::Wheel`] deltas instead of
    /// applying them as a step. Off by default — fast wheel users dislike
    /// the latency, and free-spinning wheels at 60+ Hz produce overlapping
    /// tweens. Trackpad / pixel deltas always bypass this path.
    pub smooth_wheel: bool,
    /// Tween duration for `smooth_wheel`.
    pub wheel_smooth_duration: Duration,
    /// Allow the offset to stretch past `[0, max_scroll]` during a gesture
    /// (and overshoot past it on a fling), then spring back. Off by
    /// default — opt in for native macOS / iOS feel.
    pub rubber_band: bool,
    /// Maximum stretch (in pixels) past either edge in rubber-band mode.
    /// Incoming deltas are tapered as the offset approaches this distance.
    pub max_overscroll: f32,
    /// Spring `response` (perceived bounce time, seconds) used for the
    /// rubber-band spring-back animation when a stretched gesture ends or
    /// a fling overshoots an edge.
    pub spring_back_response: f32,
    /// Spring damping ratio for the spring-back animation. `1.0` is
    /// critical (no overshoot); lower values bounce.
    pub spring_back_damping: f32,
}

impl Default for ScrollPhysics {
    fn default() -> Self {
        Self {
            enabled: true,
            friction: 4.5,
            min_fling_velocity: 50.0,
            max_velocity: 8000.0,
            velocity_window: Duration::from_millis(100),
            settling_epsilon: 5.0,
            os_inertia_window: Duration::from_millis(50),
            smooth_wheel: false,
            wheel_smooth_duration: Duration::from_millis(150),
            rubber_band: false,
            max_overscroll: 250.0,
            spring_back_response: 0.4,
            spring_back_damping: 0.86,
        }
    }
}

impl ScrollPhysics {
    /// Disable momentum entirely.
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            friction: 4.5,
            min_fling_velocity: 50.0,
            max_velocity: 8000.0,
            velocity_window: Duration::from_millis(100),
            settling_epsilon: 5.0,
            os_inertia_window: Duration::from_millis(50),
            smooth_wheel: false,
            wheel_smooth_duration: Duration::from_millis(150),
            rubber_band: false,
            max_overscroll: 250.0,
            spring_back_response: 0.4,
            spring_back_damping: 0.86,
        }
    }

    /// Build the [`AnimationSpec`] used for the rubber-band spring-back
    /// animation. Allocates because `AnimationSpec` carries an internal `Spring`.
    pub(crate) fn spring_back_animation(&self) -> AnimationSpec {
        AnimationSpec::spring(
            Spring::from_response_damping_ratio(
                self.spring_back_response,
                self.spring_back_damping,
            )
            .expect("validated scroll spring parameters"),
        )
    }

    /// Build the [`AnimationSpec`] used for `smooth_wheel` tweens.
    pub(crate) fn wheel_animation(&self) -> AnimationSpec {
        AnimationSpec::tween(self.wheel_smooth_duration, Curve::EaseOut)
    }

    /// Apply rubber-band resistance to a raw delta. Returns the delta to
    /// actually integrate into the offset.
    ///
    /// `current` is the visible offset *before* this delta is applied.
    /// `min..=max` is the unstretched valid range for the offset on this
    /// axis. As the offset moves past either edge, additional input is
    /// tapered linearly until it reaches `max_overscroll` and stops.
    pub(crate) fn rubber_band_delta(&self, current: f32, delta: f32, min: f32, max: f32) -> f32 {
        if !self.rubber_band || self.max_overscroll <= 0.0 {
            return delta;
        }
        let stretch = if current > max {
            current - max
        } else if current < min {
            min - current
        } else {
            0.0
        };
        let pulling_further = (current >= max && delta > 0.0) || (current <= min && delta < 0.0);
        if pulling_further && stretch > 0.0 {
            let factor = (1.0 - stretch / self.max_overscroll).clamp(0.0, 1.0);
            delta * factor
        } else {
            delta
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct VelocitySample {
    dx: f32,
    dy: f32,
    t: Instant,
}

/// Bounded ring of recent scroll deltas used to estimate release velocity.
///
/// Stores deltas in **offset coordinates** — i.e., the value the caller adds
/// to `scroll_offset` (positive = scrolling forward through content). The
/// caller is responsible for performing that sign flip before pushing.
///
/// The `now: Instant` arguments threaded through this type are pointer
/// event timestamps (real-time input), not animation time — exempt from
/// the pull-sample audit gate.
#[derive(Debug, Default)]
pub(crate) struct VelocityTracker {
    samples: [Option<VelocitySample>; 8],
    head: usize,
}

impl VelocityTracker {
    fn push(&mut self, dx: f32, dy: f32, t: Instant) {
        self.samples[self.head] = Some(VelocitySample { dx, dy, t });
        self.head = (self.head + 1) % self.samples.len();
    }

    fn clear(&mut self) {
        self.samples = Default::default();
        self.head = 0;
    }

    /// Compute weighted-mean velocity (px/s) over samples within `window`
    /// of `now`: total in-window displacement over the time from the
    /// earliest in-window sample to `now`.
    ///
    /// A single in-window sample still produces an estimate — a fast
    /// flick can coalesce into ONE event, and suppressing it would kill
    /// the fling entirely (audit J5). Returns `(0.0, 0.0)` only when no
    /// sample is usable or the elapsed time is zero (no rate can be
    /// estimated); downstream `min_fling_velocity` filtering rejects
    /// the noise-level estimates a slow lone sample produces.
    #[allow(clippy::similar_names)]
    fn velocity(&self, now: Instant, window: Duration) -> (f32, f32) {
        let cutoff = now.checked_sub(window).unwrap_or(now);
        let mut earliest: Option<Instant> = None;
        let mut total_dx = 0.0_f32;
        let mut total_dy = 0.0_f32;

        for sample in self.samples.iter().flatten() {
            if sample.t < cutoff {
                continue;
            }
            total_dx += sample.dx;
            total_dy += sample.dy;
            earliest = Some(match earliest {
                Some(prev) if prev <= sample.t => prev,
                _ => sample.t,
            });
        }

        let Some(earliest) = earliest else {
            return (0.0, 0.0);
        };

        let dt = now.saturating_duration_since(earliest).as_secs_f32();
        if dt <= f32::EPSILON {
            return (0.0, 0.0);
        }

        (total_dx / dt, total_dy / dt)
    }

    #[cfg(test)]
    fn sample_count(&self) -> usize {
        self.samples.iter().filter(|s| s.is_some()).count()
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingDecay {
    velocity_x: f32,
    velocity_y: f32,
    origin: ScrollOffset,
    deadline: Instant,
}

/// Updates pushed by a per-axis controller listener since the last call
/// to [`MomentumState::take_offset_updates`]. `Some(value)` means a
/// listener wrote a new offset on that axis; `None` means no update
/// since the last drain.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct PendingOffset {
    pub x: Option<f32>,
    pub y: Option<f32>,
}

/// What kind of motion is currently animating an axis. Used by
/// [`MomentumState::is_decaying`] to distinguish friction-driven coast
/// (eligible for rubber-band edge takeover into a spring-back) from
/// other simulations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MomentumKind {
    Decay,
    Tween,
    /// A discrete-wheel tween. Kept distinct from programmatic tweens so
    /// consecutive wheel clicks can accumulate against the prior wheel
    /// destination without inheriting a `scroll_to_animated` target.
    WheelTween,
}

#[derive(Debug, Default, Clone, Copy)]
struct AxisMotion {
    kind: Option<MomentumKind>,
    target: Option<f32>,
}

/// Captured at mount. Value listeners use it to request attributed host
/// layout + paint; the terminal status listener uses it for the one retained
/// ownership-state rebuild when motion settles.
#[derive(Clone)]
struct MomentumNotify {
    registry: Arc<DirtyRegistry>,
    id: ElementId,
}

impl std::fmt::Debug for MomentumNotify {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MomentumNotify")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// State machine driving momentum for a single scroll surface.
///
/// Owned by the surface's element. In the push-based model, per-axis
/// motion is owned by an [`AnimationController`] running an arbitrary
/// [`Simulation`]. The controller's listener writes the new offset
/// into [`Self::pending_offset`] and uses [`MomentumNotify`] to request the
/// attributed layout pass that consumes the cell. Controller and surface
/// tickers keep frames alive without entering the scheduler's coarse
/// full-tree-layout channel. Only the terminal status edge enters the rebuild
/// dirty set, so nonterminal ticks do not recompose the view factory.
///
/// External entry points:
///
/// 1. [`Self::attach`] — call from `on_mount` with the scheduler +
///    dirty-registry handle + element id. Without this, animate / decay
///    calls retain bookkeeping but create no controllers, which keeps
///    scheduler-free state-machine tests deterministic.
/// 2. [`Self::take_offset_updates`] — call at the top of `layout()`.
///    Returns the new offset values written by axis controllers since
///    the last call; `None` per axis means no update.
/// 3. [`Self::note_scroll`] — call from `on_pointer_signal` after
///    applying the immediate delta to the scroll offset. Records
///    velocity samples and decides whether to start, defer, or cancel
///    decay. Keeps `now: Instant` for the velocity tracker
///    (real-time input).
/// 4. [`Self::cancel`] — drop in-flight motion. Safe to call repeatedly.
pub(crate) struct MomentumState {
    physics: ScrollPhysics,
    tracker: VelocityTracker,
    pending: Option<PendingDecay>,

    /// Persistent per-axis controllers, allocated once at mount and retained
    /// across every retarget. Constructed unbounded because scroll offsets can
    /// travel arbitrarily far.
    controller_x: Option<AnimationController>,
    controller_y: Option<AnimationController>,
    _sub_x: Option<ListenerHandle>,
    _sub_y: Option<ListenerHandle>,
    _status_sub_x: Option<ListenerHandle>,
    _status_sub_y: Option<ListenerHandle>,

    /// Per-axis simulation ownership shared with the terminal listener.
    /// Completion clears both kind and destination without rebuilding the
    /// controller, so one controller and listener set survive every run.
    motion_x: Arc<Mutex<AxisMotion>>,
    motion_y: Arc<Mutex<AxisMotion>>,

    /// Cell into which axis listeners write their per-frame value.
    /// Scroll surfaces drain this at layout time.
    pending_offset: Arc<Mutex<PendingOffset>>,
    /// Last absolute controller sample drained through the anchored-grid local
    /// displacement API. Absolute finite-scroll consumers do not read these.
    local_last_x: f32,
    local_last_y: f32,

    /// Captured at mount; `None` for unit tests that exercise the state
    /// machine without a scheduler. When `None`, animate/decay calls
    /// silently skip controller installation (the state-machine
    /// bookkeeping still runs).
    scheduler: Option<Arc<SchedulerBinding>>,
    notify: Option<MomentumNotify>,

    /// Resolved discrete-wheel timing, cached by exactly the authored input
    /// that can change it. Cloning the resolved spec clones its internal Arc;
    /// steady-state wheel samples do not rebuild an `AnimationSpec`.
    wheel_animation_cache_key: Option<(Duration, AnimationPolicy)>,
    wheel_animation_cache: Option<ResolvedAnimationSpec>,

    /// Seeded release velocity per axis, captured at the moment a
    /// friction simulation starts (for test inspection — Flutter's
    /// equivalent test surface reads this via `simulation.velocity`,
    /// but our trait does not expose live simulation state).
    #[cfg(test)]
    seeded_velocity_x: Option<f32>,
    #[cfg(test)]
    seeded_velocity_y: Option<f32>,
}

impl std::fmt::Debug for MomentumState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MomentumState")
            .field("physics", &self.physics)
            .field("pending", &self.pending)
            .field("motion_x", &*self.motion_x.lock())
            .field("motion_y", &*self.motion_y.lock())
            .field("attached", &self.scheduler.is_some())
            .finish()
    }
}

impl MomentumState {
    pub fn new(physics: ScrollPhysics) -> Self {
        Self {
            physics,
            tracker: VelocityTracker::default(),
            pending: None,
            controller_x: None,
            controller_y: None,
            _sub_x: None,
            _sub_y: None,
            _status_sub_x: None,
            _status_sub_y: None,
            motion_x: Arc::new(Mutex::new(AxisMotion::default())),
            motion_y: Arc::new(Mutex::new(AxisMotion::default())),
            pending_offset: Arc::new(Mutex::new(PendingOffset::default())),
            local_last_x: 0.0,
            local_last_y: 0.0,
            scheduler: None,
            notify: None,
            wheel_animation_cache_key: None,
            wheel_animation_cache: None,
            #[cfg(test)]
            seeded_velocity_x: None,
            #[cfg(test)]
            seeded_velocity_y: None,
        }
    }

    /// Attach the scheduler + dirty-registry handle so animations can
    /// drive controllers. Call from `on_mount`. Idempotent — re-attach
    /// silently replaces the previously stored handles.
    pub fn attach(
        &mut self,
        scheduler: Arc<SchedulerBinding>,
        registry: Arc<DirtyRegistry>,
        id: ElementId,
    ) {
        self.detach();
        self.scheduler = Some(Arc::clone(&scheduler));
        self.notify = Some(MomentumNotify { registry, id });
        self.attach_axis(Axis::X, &scheduler);
        self.attach_axis(Axis::Y, &scheduler);
    }

    /// Drop the scheduler / dirty-registry handles and stop all
    /// controllers. Call from `on_unmount`.
    pub fn detach(&mut self) {
        self.cancel();
        self.controller_x = None;
        self.controller_y = None;
        self._sub_x = None;
        self._sub_y = None;
        self._status_sub_x = None;
        self._status_sub_y = None;
        self.scheduler = None;
        self.notify = None;
    }

    pub fn physics(&self) -> &ScrollPhysics {
        &self.physics
    }

    pub fn set_physics(&mut self, physics: ScrollPhysics) {
        let was_enabled = self.physics.enabled;
        self.physics = physics;
        if was_enabled && !physics.enabled {
            self.cancel();
        }
    }

    /// Resolve the discrete-wheel tween once per duration/policy pair.
    ///
    /// Ineligible physics returns before constructing a spec. Eligible
    /// steady-state samples clone the cached resolved spec's internal Arc.
    pub fn resolved_wheel_animation(
        &mut self,
        policy: AnimationPolicy,
    ) -> Option<ResolvedAnimationSpec> {
        if !self.physics.enabled || !self.physics.smooth_wheel {
            return None;
        }
        let key = (self.physics.wheel_smooth_duration, policy);
        if self.wheel_animation_cache_key != Some(key) {
            self.wheel_animation_cache = if policy.reduces_motion() {
                None
            } else {
                self.physics
                    .wheel_animation()
                    .resolve(policy, AnimationChannel::Motion)
            };
            self.wheel_animation_cache_key = Some(key);
        }
        self.wheel_animation_cache.clone()
    }

    /// `true` if a pending decay window is counting down or any axis
    /// has a simulation in flight.
    pub fn is_active(&self) -> bool {
        self.pending.is_some()
            || self.motion_x.lock().kind.is_some()
            || self.motion_y.lock().kind.is_some()
    }

    /// `true` if either axis is in friction-driven coast. Distinct
    /// from [`Self::is_active`] — used by rubber-band edge takeover
    /// (only swap a decay for a spring-back, not a tween that already
    /// targets the edge).
    pub fn is_decaying(&self) -> bool {
        matches!(self.motion_x.lock().kind, Some(MomentumKind::Decay))
            || matches!(self.motion_y.lock().kind, Some(MomentumKind::Decay))
    }

    /// Drain any pending offset writes pushed by axis controller
    /// listeners since the last call. Empty `PendingOffset` (both
    /// fields `None`) means no controller advanced this frame.
    pub fn take_offset_updates(&self) -> PendingOffset {
        std::mem::take(&mut *self.pending_offset.lock())
    }

    /// Record a displacement sample for an anchored consumer. New controller
    /// runs use a zero origin so no global content coordinate enters the
    /// simulation. An in-flight retarget preserves its local controller
    /// coordinate so already-consumed displacement is never replayed.
    pub fn note_displacement(
        &mut self,
        delta_x: f32,
        delta_y: f32,
        phase: TouchPhase,
        source: ScrollSource,
        now: Instant,
    ) {
        if matches!(
            phase,
            TouchPhase::Started | TouchPhase::Ended | TouchPhase::Cancelled
        ) {
            self.local_last_x = 0.0;
            self.local_last_y = 0.0;
        }
        self.note_scroll(delta_x, delta_y, phase, source, ScrollOffset::ZERO, now);
    }

    /// Drain controller samples as local increments since the prior sample.
    pub fn take_displacement_updates(&mut self) -> PendingOffset {
        let absolute = self.take_offset_updates();
        PendingOffset {
            x: absolute.x.map(|value| {
                let delta = value - self.local_last_x;
                self.local_last_x = value;
                delta
            }),
            y: absolute.y.map(|value| {
                let delta = value - self.local_last_y;
                self.local_last_y = value;
                delta
            }),
        }
    }

    /// Add a bounded smooth-wheel displacement for an anchored consumer.
    pub fn add_wheel_displacement(
        &mut self,
        delta_x: f32,
        delta_y: f32,
        remaining_x: f64,
        remaining_y: f64,
        animation: ResolvedAnimationSpec,
    ) -> bool {
        if !self.physics.enabled || !self.physics.smooth_wheel {
            return false;
        }
        self.pending = None;
        let mut active = false;
        for (axis, delta, remaining) in [
            (Axis::X, delta_x, remaining_x),
            (Axis::Y, delta_y, remaining_y),
        ] {
            if delta.abs() <= f32::EPSILON || !remaining.is_finite() {
                continue;
            }
            let motion = *self.axis_motion(axis).lock();
            let (kind, prior_target) = (motion.kind, motion.target);
            let was_wheel_tween = matches!(kind, Some(MomentumKind::WheelTween));
            if !was_wheel_tween {
                match axis {
                    Axis::X => self.local_last_x = 0.0,
                    Axis::Y => self.local_last_y = 0.0,
                }
            }
            let current = match axis {
                Axis::X => self.local_last_x,
                Axis::Y => self.local_last_y,
            };
            let base = if was_wheel_tween {
                prior_target.unwrap_or(current)
            } else {
                current
            };
            let capacity = remaining.max(0.0).min(f64::from(f32::MAX)) as f32;
            let boundary = current + delta.signum() * capacity;
            let requested = base + delta;
            let target = if delta > 0.0 {
                requested.min(boundary)
            } else {
                requested.max(boundary)
            };
            if (target - base).abs() <= f32::EPSILON {
                active |= was_wheel_tween;
                continue;
            }
            if (target - current).abs() <= f32::EPSILON {
                self.stop_axis(axis);
                continue;
            }
            self.start_axis_with_kind(axis, current, target, &animation, MomentumKind::WheelTween);
            active = true;
        }
        active
    }

    pub fn animate_displacement(&mut self, target: ScrollOffset, animation: ResolvedAnimationSpec) {
        let x_origin = if self
            .controller_x
            .as_ref()
            .is_some_and(AnimationController::is_animating)
        {
            self.local_last_x
        } else {
            self.local_last_x = 0.0;
            0.0
        };
        let y_origin = if self
            .controller_y
            .as_ref()
            .is_some_and(AnimationController::is_animating)
        {
            self.local_last_y
        } else {
            self.local_last_y = 0.0;
            0.0
        };
        let origin = ScrollOffset::new(x_origin, y_origin);
        self.animate_to(
            ScrollOffset::new(x_origin + target.x, y_origin + target.y),
            origin,
            animation,
        );
    }

    /// Record a normalized scroll phase/delta pair. Call after the caller has applied
    /// `(delta_offset_x, delta_offset_y)` directly to the scroll offset.
    ///
    /// `delta_offset_*` are in offset coordinates: positive = scroll offset
    /// increased (revealing content further into the scrollable). This is
    /// the negated content-motion delta returned by
    /// [`crate::input::ScrollDelta::content_delta_pixels`].
    ///
    /// `current` is the post-apply scroll offset; it is captured as the
    /// origin if this `Ended` event triggers decay.
    ///
    /// `source` selects the momentum policy directly: discrete wheel input
    /// starts decay immediately at a terminal sample, while precision-wheel
    /// and trackpad sources honor the OS-inertia guard.
    ///
    /// `now: Instant` is the pointer event timestamp (real-time input),
    /// used by [`VelocityTracker`] — exempt from the pull-sample gate.
    #[allow(clippy::similar_names)]
    pub fn note_scroll(
        &mut self,
        delta_offset_x: f32,
        delta_offset_y: f32,
        phase: TouchPhase,
        source: ScrollSource,
        current: ScrollOffset,
        now: Instant,
    ) {
        // Cancellation is unconditional recovery, including when physics was
        // disabled or reconfigured after motion began. It discards velocity,
        // pending OS-inertia promotion, controller writes, decay, and tweens.
        if matches!(phase, TouchPhase::Cancelled) {
            self.cancel();
            return;
        }
        if !self.physics.enabled {
            return;
        }

        match phase {
            TouchPhase::Started => {
                self.cancel_decay_only();
                self.cancel_tweens();
                self.tracker.clear();
                self.pending = None;
                if delta_offset_x != 0.0 || delta_offset_y != 0.0 {
                    self.tracker.push(delta_offset_x, delta_offset_y, now);
                }
            }
            TouchPhase::Moved => {
                if let Some(pending) = self.pending.take() {
                    if now <= pending.deadline {
                        return;
                    }
                    self.start_decay_from_pending(pending);
                }
                if delta_offset_x != 0.0 || delta_offset_y != 0.0 {
                    self.tracker.push(delta_offset_x, delta_offset_y, now);
                }
            }
            TouchPhase::Ended => {
                let (raw_vx, raw_vy) = self.tracker.velocity(now, self.physics.velocity_window);
                let vx = clamp_velocity(raw_vx, self.physics.max_velocity);
                let vy = clamp_velocity(raw_vy, self.physics.max_velocity);

                self.tracker.clear();

                let speed = (vx * vx + vy * vy).sqrt();
                if speed < self.physics.min_fling_velocity {
                    return;
                }

                match source {
                    ScrollSource::WheelPixels | ScrollSource::Trackpad => {
                        self.pending = Some(PendingDecay {
                            velocity_x: vx,
                            velocity_y: vy,
                            origin: current,
                            deadline: now + self.physics.os_inertia_window,
                        });
                    }
                    ScrollSource::Wheel => {
                        self.start_decay(current, vx, vy);
                    }
                }
            }
            TouchPhase::Cancelled => unreachable!("cancel returned before the physics gate"),
        }
    }

    /// Promote any pending OS-inertia-window decay if its deadline has
    /// passed. Call this from the host's `take_offset_updates` consumer
    /// so a pending fling kicks in once the wait window elapses (without
    /// requiring an additional `Moved` event).
    ///
    /// `now: Instant` is the host's frame time (whichever wall-clock
    /// timestamp the host uses to deadline-check the OS-inertia window).
    /// Real-time input gating — exempt from the pull-sample gate.
    pub fn promote_pending_if_expired(&mut self, now: Instant) {
        if let Some(pending) = self.pending
            && now >= pending.deadline
        {
            self.pending = None;
            self.start_decay_from_pending(pending);
        }
    }

    /// Tween the offset on both axes to `target` over `animation`. Cancels
    /// any in-flight decay or pending state. Used for programmatic
    /// `scroll_to_animated` and rubber-band spring-back.
    pub fn animate_to(
        &mut self,
        target: ScrollOffset,
        current: ScrollOffset,
        animation: ResolvedAnimationSpec,
    ) {
        self.pending = None;
        self.tracker.clear();
        self.start_axis(Axis::X, current.x, target.x, &animation);
        self.start_axis(Axis::Y, current.y, target.y, &animation);
    }

    /// Tween the y axis to `target_y`; the x axis is left alone. Only the
    /// vertical-only momentum tests drive a single axis.
    #[cfg(test)]
    pub fn animate_y_to(
        &mut self,
        target_y: f32,
        current_y: f32,
        animation: ResolvedAnimationSpec,
    ) {
        self.pending = None;
        self.tracker.clear();
        self.start_axis(Axis::Y, current_y, target_y, &animation);
    }

    /// Add a wheel-click delta and retarget a bounded wheel tween.
    ///
    /// Wheel destinations accumulate across consecutive clicks, but never
    /// inherit a programmatic tween's destination and never exceed the
    /// surface's current scroll extent. Returns `true` when a wheel tween is
    /// active after the call; `false` means the sample could not move this
    /// surface and may chain to an ancestor.
    #[allow(clippy::similar_names)]
    pub fn add_wheel_delta(
        &mut self,
        delta_offset_x: f32,
        delta_offset_y: f32,
        current: ScrollOffset,
        max_scroll: ScrollOffset,
        animation: ResolvedAnimationSpec,
    ) -> bool {
        if !self.physics.enabled || !self.physics.smooth_wheel {
            return false;
        }
        self.pending = None;
        let mut active = false;
        if delta_offset_x.abs() > f32::EPSILON {
            active |= self.retarget_wheel_axis(
                Axis::X,
                delta_offset_x,
                current.x,
                max_scroll.x,
                &animation,
            );
        }
        if delta_offset_y.abs() > f32::EPSILON {
            active |= self.retarget_wheel_axis(
                Axis::Y,
                delta_offset_y,
                current.y,
                max_scroll.y,
                &animation,
            );
        }
        active
    }

    /// Stop controller-driven motion because direct user input now owns the
    /// offset. The velocity tracker and pending pixel-inertia window remain
    /// intact: a macOS OS-inertia tail is itself a stream of user-input
    /// samples and must retain its existing suppression semantics.
    pub fn interrupt_animated_motion(&mut self) -> bool {
        let interrupted =
            self.motion_x.lock().kind.is_some() || self.motion_y.lock().kind.is_some();
        self.stop_axis(Axis::X);
        self.stop_axis(Axis::Y);
        *self.pending_offset.lock() = PendingOffset::default();
        interrupted
    }

    /// Drop all in-flight motion. Safe to call repeatedly.
    pub fn cancel(&mut self) {
        self.stop_axis(Axis::X);
        self.stop_axis(Axis::Y);
        self.pending = None;
        self.tracker.clear();
        *self.pending_offset.lock() = PendingOffset::default();
    }

    fn cancel_decay_only(&mut self) {
        if matches!(self.motion_x.lock().kind, Some(MomentumKind::Decay)) {
            self.stop_axis(Axis::X);
        }
        if matches!(self.motion_y.lock().kind, Some(MomentumKind::Decay)) {
            self.stop_axis(Axis::Y);
        }
        self.pending = None;
    }

    fn cancel_tweens(&mut self) {
        if matches!(
            self.motion_x.lock().kind,
            Some(MomentumKind::Tween | MomentumKind::WheelTween)
        ) {
            self.stop_axis(Axis::X);
        }
        if matches!(
            self.motion_y.lock().kind,
            Some(MomentumKind::Tween | MomentumKind::WheelTween)
        ) {
            self.stop_axis(Axis::Y);
        }
    }

    fn start_decay(&mut self, origin: ScrollOffset, vx: f32, vy: f32) {
        if vx.abs() >= f32::EPSILON {
            self.start_friction(Axis::X, origin.x, vx);
        }
        if vy.abs() >= f32::EPSILON {
            self.start_friction(Axis::Y, origin.y, vy);
        }
    }

    fn start_decay_from_pending(&mut self, pending: PendingDecay) {
        self.start_decay(pending.origin, pending.velocity_x, pending.velocity_y);
    }

    fn start_friction(&mut self, axis: Axis, origin: f32, v0: f32) {
        let sim = FrictionSimulation::with_epsilon(
            f64::from(self.physics.friction),
            f64::from(origin),
            f64::from(v0),
            f64::from(self.physics.settling_epsilon),
        );
        self.install_axis_simulation(axis, Box::new(sim), MomentumKind::Decay, None);
        #[cfg(test)]
        match axis {
            Axis::X => self.seeded_velocity_x = Some(v0),
            Axis::Y => self.seeded_velocity_y = Some(v0),
        }
    }

    fn start_axis(
        &mut self,
        axis: Axis,
        from: f32,
        target: f32,
        animation: &ResolvedAnimationSpec,
    ) {
        self.start_axis_with_kind(axis, from, target, animation, MomentumKind::Tween);
    }

    fn start_axis_with_kind(
        &mut self,
        axis: Axis,
        from: f32,
        target: f32,
        animation: &ResolvedAnimationSpec,
        kind: MomentumKind,
    ) {
        if (target - from).abs() <= f32::EPSILON {
            self.stop_axis(axis);
            return;
        }
        self.clear_pending_axis(axis);
        let controller = self.axis_controller(axis).cloned();
        if let Some(controller) = &controller
            && !controller.is_animating()
        {
            controller.set_value(f64::from(from));
        }
        *self.axis_motion(axis).lock() = AxisMotion {
            kind: Some(kind),
            target: Some(target),
        };
        if let Some(controller) = controller {
            drop(controller.animate_to(f64::from(target), animation.clone()));
            // Immediate specs finish synchronously. AnimationController
            // intentionally suppresses duplicate terminal-status callbacks,
            // so a persistent controller that was already Completed or
            // Dismissed may not notify our status listener on this run.
            // Mirror the actual controller ownership directly to avoid a
            // logical motion flag (and host ticker) surviving forever.
            if !controller.is_animating() {
                *self.axis_motion(axis).lock() = AxisMotion::default();
            }
        }
    }

    fn retarget_wheel_axis(
        &mut self,
        axis: Axis,
        delta: f32,
        current: f32,
        max_scroll: f32,
        animation: &ResolvedAnimationSpec,
    ) -> bool {
        let motion = *self.axis_motion(axis).lock();
        let (kind, prior_target) = (motion.kind, motion.target);
        let was_wheel_tween = matches!(kind, Some(MomentumKind::WheelTween));
        let base = if was_wheel_tween {
            prior_target.unwrap_or(current)
        } else {
            current
        };
        let target = (base + delta).clamp(0.0, max_scroll.max(0.0));

        if was_wheel_tween && (target - base).abs() <= f32::EPSILON {
            return true;
        }
        if (target - current).abs() <= f32::EPSILON {
            self.stop_axis(axis);
            return false;
        }

        self.start_axis_with_kind(axis, current, target, animation, MomentumKind::WheelTween);
        true
    }

    fn install_axis_simulation(
        &mut self,
        axis: Axis,
        simulation: Box<dyn Simulation>,
        kind: MomentumKind,
        tween_target: Option<f32>,
    ) {
        *self.axis_motion(axis).lock() = AxisMotion {
            kind: Some(kind),
            target: tween_target,
        };
        self.clear_pending_axis(axis);
        let Some(controller) = self.axis_controller(axis).cloned() else {
            return;
        };
        drop(controller.animate_with(simulation));
        if !controller.is_animating() {
            *self.axis_motion(axis).lock() = AxisMotion::default();
        }
    }

    fn attach_axis(&mut self, axis: Axis, scheduler: &Arc<SchedulerBinding>) {
        // Momentum drives layout: the listener below attributes the relayout to this node.
        let controller = AnimationController::unbounded(
            scheduler,
            crate::frame::Lane::Layout,
            crate::frame::Activity::Essential,
        );
        let pending = Arc::clone(&self.pending_offset);
        let notify = self.notify.clone();
        let controller_handle = controller.clone();
        let listener = controller.add_listener(move || {
            #[allow(clippy::cast_possible_truncation)]
            let value = controller_handle.value() as f32;
            {
                let mut cell = pending.lock();
                match axis {
                    Axis::X => cell.x = Some(value),
                    Axis::Y => cell.y = Some(value),
                }
            }
            if let Some(n) = &notify {
                n.registry.record_layout_changed(n.id);
                n.registry
                    .mark_dirty_with_kind(n.id, crate::component::DirtyKind::Paint);
            }
        });
        let motion = Arc::clone(self.axis_motion(axis));
        let notify_clear = self.notify.clone();
        let status_listener = controller.add_status_listener(move |status| {
            if matches!(
                status,
                AnimationStatus::Completed | AnimationStatus::Dismissed
            ) {
                *motion.lock() = AxisMotion::default();
                if let Some(n) = &notify_clear {
                    n.registry.mark_dirty_animation(n.id);
                }
            }
        });
        match axis {
            Axis::X => {
                self.controller_x = Some(controller.clone());
                self._sub_x = Some(listener);
                self._status_sub_x = Some(status_listener);
            }
            Axis::Y => {
                self.controller_y = Some(controller.clone());
                self._sub_y = Some(listener);
                self._status_sub_y = Some(status_listener);
            }
        }
    }

    fn stop_axis(&mut self, axis: Axis) {
        if let Some(controller) = self.axis_controller(axis) {
            controller.stop();
        }
        *self.axis_motion(axis).lock() = AxisMotion::default();
        self.clear_pending_axis(axis);
        #[cfg(test)]
        match axis {
            Axis::X => self.seeded_velocity_x = None,
            Axis::Y => self.seeded_velocity_y = None,
        }
    }

    fn axis_motion(&self, axis: Axis) -> &Arc<Mutex<AxisMotion>> {
        match axis {
            Axis::X => &self.motion_x,
            Axis::Y => &self.motion_y,
        }
    }

    fn axis_controller(&self, axis: Axis) -> Option<&AnimationController> {
        match axis {
            Axis::X => self.controller_x.as_ref(),
            Axis::Y => self.controller_y.as_ref(),
        }
    }

    fn clear_pending_axis(&self, axis: Axis) {
        let mut pending = self.pending_offset.lock();
        match axis {
            Axis::X => pending.x = None,
            Axis::Y => pending.y = None,
        }
    }

    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub(crate) fn decay_velocity_y(&self) -> Option<f32> {
        // Reading the live velocity off the controller would require
        // peeking at the simulation; for the existing tests we only
        // need to know whether a y-axis decay was kicked, and recover
        // the seeded velocity. Track separately.
        self.seeded_velocity_y
    }

    #[cfg(test)]
    pub(crate) fn decay_velocity_x(&self) -> Option<f32> {
        self.seeded_velocity_x
    }

    #[cfg(test)]
    pub(crate) fn velocity_sample_count(&self) -> usize {
        self.tracker.sample_count()
    }

    #[cfg(test)]
    pub(crate) fn is_tweening(&self) -> bool {
        matches!(
            self.motion_x.lock().kind,
            Some(MomentumKind::Tween | MomentumKind::WheelTween)
        ) || matches!(
            self.motion_y.lock().kind,
            Some(MomentumKind::Tween | MomentumKind::WheelTween)
        )
    }

    #[cfg(test)]
    pub(crate) fn tween_target_y(&self) -> Option<f32> {
        self.motion_y.lock().target
    }
}

#[derive(Clone, Copy)]
enum Axis {
    X,
    Y,
}

fn clamp_velocity(v: f32, cap: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    v.clamp(-cap, cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(spec: AnimationSpec) -> ResolvedAnimationSpec {
        spec.resolve(
            crate::animation::AnimationPolicy::Normal,
            crate::animation::AnimationChannel::Motion,
        )
        .expect("normal motion resolves")
    }

    fn attach_state(state: &mut MomentumState, start: Instant) -> Arc<SchedulerBinding> {
        let clock = Arc::new(crate::animation::FakeAnimationClock::new(start))
            as Arc<dyn crate::animation::AnimationClock>;
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let binding = SchedulerBinding::new(clock, tx);
        state.attach(
            Arc::clone(&binding),
            Arc::new(DirtyRegistry::new()),
            ElementId::new(),
        );
        binding
    }

    fn pump(binding: &Arc<SchedulerBinding>, instant: Instant) {
        binding.handle_begin_frame(instant);
        binding.handle_post_frame_callbacks();
    }

    fn ts(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn velocity_tracker_returns_zero_with_too_few_samples() {
        let tracker = VelocityTracker::default();
        let now = Instant::now();
        assert_eq!(
            tracker.velocity(now, Duration::from_millis(100)),
            (0.0, 0.0)
        );
    }

    /// One fast flick can coalesce into a SINGLE in-window sample (the
    /// OS batches the displacement into one event). That flick must
    /// still yield momentum: estimate `delta / dt` from the lone sample
    /// to the release instant instead of suppressing decay (audit J5).
    #[test]
    fn velocity_tracker_estimates_from_a_single_coalesced_sample() {
        let mut tracker = VelocityTracker::default();
        let start = Instant::now();
        // One coalesced event: 40 px of displacement, released 16 ms later.
        tracker.push(0.0, 40.0, start);
        let (_, vy) = tracker.velocity(ts(start, 16), Duration::from_millis(100));
        let expected = 40.0 / 0.016; // 2500 px/s
        assert!(
            (vy - expected).abs() < 5.0,
            "single-sample flick must produce momentum; expected ~{expected}, got {vy}"
        );
    }

    /// Degenerate single sample: release carries the same timestamp as
    /// the sample (dt = 0). No rate can be estimated — return zero
    /// instead of dividing by zero.
    #[test]
    fn velocity_tracker_single_sample_with_zero_dt_returns_zero() {
        let mut tracker = VelocityTracker::default();
        let start = Instant::now();
        tracker.push(0.0, 40.0, start);
        assert_eq!(
            tracker.velocity(start, Duration::from_millis(100)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn velocity_tracker_computes_axis_velocity() {
        let mut tracker = VelocityTracker::default();
        let start = Instant::now();
        for i in 0..5 {
            tracker.push(0.0, 20.0, ts(start, i * 16));
        }
        let (_, vy) = tracker.velocity(ts(start, 4 * 16), Duration::from_millis(100));
        let dt = (4.0 * 16.0) / 1000.0;
        let expected = (20.0 * 5.0) / dt;
        assert!(
            (vy - expected).abs() < 5.0,
            "expected ~{expected}, got {vy}"
        );
    }

    #[test]
    fn velocity_tracker_drops_samples_outside_window() {
        let mut tracker = VelocityTracker::default();
        let start = Instant::now();
        // Stale outlier well outside the window — must not contaminate.
        tracker.push(0.0, 1_000_000.0, start);
        for i in 0..3 {
            tracker.push(0.0, 10.0, ts(start, 200 + i * 16));
        }
        let (_, vy) = tracker.velocity(ts(start, 200 + 32), Duration::from_millis(100));
        // Three in-window samples of 10 over 32 ms → ~937.5 px/s. If the
        // stale outlier were included, vy would be in the millions.
        assert!(vy < 5_000.0, "stale sample contaminated velocity: {vy}");
        assert!(vy > 500.0, "in-window samples were under-counted: {vy}");
    }

    #[test]
    fn below_threshold_velocity_does_not_kick_decay() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                0.5,
                TouchPhase::Moved,
                ScrollSource::WheelPixels,
                ScrollOffset::new(0.0, (i as f32) * 0.5),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::WheelPixels,
            ScrollOffset::new(0.0, 2.5),
            ts(start, 80),
        );
        assert!(!state.has_pending());
        assert!(!state.is_decaying());
        assert!(!state.is_active());
    }

    #[test]
    fn cancelled_phase_drops_state() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                20.0,
                TouchPhase::Moved,
                ScrollSource::WheelPixels,
                ScrollOffset::new(0.0, (i * 20) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Cancelled,
            ScrollSource::WheelPixels,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 80),
        );
        assert!(!state.has_pending());
        assert!(!state.is_decaying());
        assert_eq!(state.velocity_sample_count(), 0);
    }

    #[test]
    fn ended_on_discrete_wheel_source_kicks_decay_synchronously() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                20.0,
                TouchPhase::Moved,
                ScrollSource::Wheel,
                ScrollOffset::new(0.0, (i * 20) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::Wheel,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 80),
        );
        // Discrete wheel input skips the OS-inertia window and kicks decay
        // immediately.
        assert!(state.is_decaying());
        assert!(!state.has_pending());
    }

    #[test]
    fn ended_on_precision_source_holds_pending_then_promotes() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                20.0,
                TouchPhase::Moved,
                ScrollSource::WheelPixels,
                ScrollOffset::new(0.0, (i * 20) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::WheelPixels,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 80),
        );
        // Precision sources wait `os_inertia_window` before promoting.
        assert!(state.has_pending());
        assert!(!state.is_decaying());

        // Promotion fires when the deadline elapses.
        state.promote_pending_if_expired(ts(start, 80 + 60));
        assert!(!state.has_pending());
        assert!(state.is_decaying());
    }

    #[test]
    fn os_inertia_tail_consumes_pending() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                20.0,
                TouchPhase::Moved,
                ScrollSource::WheelPixels,
                ScrollOffset::new(0.0, (i * 20) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::WheelPixels,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 80),
        );
        assert!(state.has_pending());

        // OS-inertia tail arrives within the window.
        state.note_scroll(
            0.0,
            10.0,
            TouchPhase::Moved,
            ScrollSource::WheelPixels,
            ScrollOffset::new(0.0, 110.0),
            ts(start, 90),
        );
        assert!(!state.has_pending(), "OS tail should consume pending");
        assert!(
            !state.is_decaying(),
            "OS tail should suppress synthetic decay"
        );
    }

    #[test]
    fn started_after_pending_promotes_then_cancels() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                20.0,
                TouchPhase::Moved,
                ScrollSource::Wheel,
                ScrollOffset::new(0.0, (i * 20) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::Wheel,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 80),
        );
        assert!(state.is_decaying());

        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Started,
            ScrollSource::WheelPixels,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 200),
        );
        // Started cancels any in-flight decay.
        assert!(!state.is_decaying());
        assert!(!state.is_active());
    }

    #[test]
    fn velocity_clamp_caps_runaway_flings() {
        let physics = ScrollPhysics {
            max_velocity: 500.0,
            ..ScrollPhysics::default()
        };
        let mut state = MomentumState::new(physics);
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                500.0,
                TouchPhase::Moved,
                ScrollSource::Wheel,
                ScrollOffset::new(0.0, (i * 500) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::Wheel,
            ScrollOffset::new(0.0, 2500.0),
            ts(start, 80),
        );
        let v0 = state.decay_velocity_y().expect("decay y");
        assert!(v0.abs() <= 500.0 + f32::EPSILON, "got {v0}");
    }

    #[test]
    fn cross_axis_velocity_is_independent() {
        let physics = ScrollPhysics {
            os_inertia_window: Duration::from_millis(0),
            ..ScrollPhysics::default()
        };
        let mut state = MomentumState::new(physics);
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                30.0,
                0.0,
                TouchPhase::Moved,
                ScrollSource::Wheel,
                ScrollOffset::new((i * 30) as f32, 0.0),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::Wheel,
            ScrollOffset::new(150.0, 0.0),
            ts(start, 80),
        );
        let vx = state.decay_velocity_x().expect("decay x");
        assert!(vx > 0.0);
        assert!(state.decay_velocity_y().is_none());
    }

    #[test]
    fn cancel_clears_decay_kind() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                20.0,
                TouchPhase::Moved,
                ScrollSource::Wheel,
                ScrollOffset::new(0.0, (i * 20) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::Wheel,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 80),
        );
        assert!(state.is_decaying());
        state.cancel();
        assert!(!state.is_decaying());
        assert!(!state.is_active());
    }

    #[test]
    fn disabled_physics_is_inert() {
        let mut state = MomentumState::new(ScrollPhysics::disabled());
        let start = Instant::now();
        for i in 0..5 {
            state.note_scroll(
                0.0,
                20.0,
                TouchPhase::Moved,
                ScrollSource::WheelPixels,
                ScrollOffset::new(0.0, (i * 20) as f32),
                ts(start, i * 16),
            );
        }
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::WheelPixels,
            ScrollOffset::new(0.0, 100.0),
            ts(start, 80),
        );
        assert!(!state.is_decaying());
        assert!(!state.has_pending());
    }

    #[test]
    fn anchored_wheel_retarget_bounds_cumulative_target_from_applied_sample() {
        let mut state = MomentumState::new(ScrollPhysics {
            smooth_wheel: true,
            ..ScrollPhysics::default()
        });
        let animation = resolved(AnimationSpec::linear(Duration::from_millis(100)));
        assert!(state.add_wheel_displacement(0.0, 20.0, 0.0, 40.0, animation.clone()));
        assert_eq!(state.tween_target_y(), Some(20.0));

        // Ten controller pixels have reached the anchored viewport, leaving
        // thirty legal pixels. The cumulative local destination is therefore
        // forty, not thirty (which would incorrectly move backward).
        state.local_last_y = 10.0;
        assert!(state.add_wheel_displacement(0.0, 20.0, 0.0, 30.0, animation));
        assert_eq!(state.tween_target_y(), Some(40.0));
    }

    #[test]
    fn wheel_retarget_preserves_controller_sample_and_forward_velocity() {
        let mut state = MomentumState::new(ScrollPhysics {
            smooth_wheel: true,
            ..ScrollPhysics::default()
        });
        let start = Instant::now();
        let binding = attach_state(&mut state, start);
        let animation = resolved(AnimationSpec::ease_out(Duration::from_millis(200)));
        assert!(state.add_wheel_delta(
            0.0,
            100.0,
            ScrollOffset::ZERO,
            ScrollOffset::new(0.0, 1_000.0),
            animation.clone(),
        ));
        pump(&binding, start);
        pump(&binding, start + Duration::from_millis(50));

        let controller = state.controller_y.as_ref().expect("attached y controller");
        let before_value = controller.value();
        let before_velocity = controller.velocity();
        assert!(before_value > 0.0);
        assert!(before_velocity > 0.0);

        assert!(state.add_wheel_delta(
            0.0,
            100.0,
            ScrollOffset::new(0.0, before_value as f32),
            ScrollOffset::new(0.0, 1_000.0),
            animation,
        ));
        let controller = state.controller_y.as_ref().expect("retained y controller");
        assert_eq!(controller.value(), before_value);
        assert!(controller.velocity() > 0.0);
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn repeated_programmatic_target_keeps_inflight_motion() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        let binding = attach_state(&mut state, start);
        let animation = resolved(AnimationSpec::linear(Duration::from_millis(200)));
        state.animate_y_to(100.0, 0.0, animation.clone());
        pump(&binding, start);
        pump(&binding, start + Duration::from_millis(50));

        let sampled = state
            .controller_y
            .as_ref()
            .expect("attached y controller")
            .value();
        assert!(sampled > 0.0 && sampled < 100.0);
        state.animate_y_to(100.0, sampled as f32, animation);

        let controller = state.controller_y.as_ref().expect("retained y controller");
        assert_eq!(controller.value(), sampled);
        assert!(state.is_active());
        assert_eq!(state.tween_target_y(), Some(100.0));
    }

    #[test]
    fn immediate_retarget_clears_motion_when_terminal_status_does_not_change() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        let _binding = attach_state(&mut state, start);
        let immediate = resolved(AnimationSpec::linear(Duration::ZERO));

        state.animate_y_to(100.0, 0.0, immediate.clone());
        assert!(!state.is_active());
        assert_eq!(state.take_offset_updates().y, Some(100.0));

        // The first forward snap leaves the persistent controller at the
        // Completed terminal status. A second forward snap intentionally does
        // not repeat that status notification, so MomentumState must observe
        // synchronous controller completion directly instead of relying on
        // the status listener as its only ownership cleanup path.
        state.animate_y_to(200.0, 100.0, immediate);

        assert_eq!(state.take_offset_updates().y, Some(200.0));
        assert!(!state.is_active());
        assert!(
            !state
                .controller_y
                .as_ref()
                .expect("attached y controller")
                .is_animating()
        );
    }

    #[test]
    fn ineligible_wheel_animation_lookup_allocates_zero() {
        let mut state = MomentumState::new(ScrollPhysics {
            smooth_wheel: false,
            ..ScrollPhysics::default()
        });
        let _warm_thread_counter = crate::alloc_counter::AllocSnapshot::current_thread();
        let before = crate::alloc_counter::AllocSnapshot::current_thread();

        let animation = state.resolved_wheel_animation(crate::animation::AnimationPolicy::Normal);

        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(animation, None);
        assert_eq!(
            delta.allocs, 0,
            "an ineligible wheel sample must not construct an AnimationSpec"
        );
    }

    #[test]
    fn warmed_wheel_animation_reuses_resolved_spec_after_irrelevant_physics_change() {
        let physics = ScrollPhysics {
            smooth_wheel: true,
            wheel_smooth_duration: Duration::from_millis(175),
            ..ScrollPhysics::default()
        };
        let mut state = MomentumState::new(physics);
        let first = state
            .resolved_wheel_animation(crate::animation::AnimationPolicy::Normal)
            .expect("normal motion resolves");

        let mut changed = physics;
        changed.friction += 1.0;
        state.set_physics(changed);
        let _warm_thread_counter = crate::alloc_counter::AllocSnapshot::current_thread();
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        let second = state
            .resolved_wheel_animation(crate::animation::AnimationPolicy::Normal)
            .expect("cached normal motion remains resolved");
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(second, first);
        assert_eq!(
            delta.allocs, 0,
            "a warmed eligible path must clone the resolved Arc, not rebuild its spec"
        );

        changed.wheel_smooth_duration = Duration::from_millis(225);
        state.set_physics(changed);
        let changed_duration = state
            .resolved_wheel_animation(crate::animation::AnimationPolicy::Normal)
            .expect("changed wheel timing resolves");
        assert_ne!(changed_duration, first);
    }

    #[test]
    fn friction_boundary_velocity_seeds_spring_back() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        let binding = attach_state(&mut state, start);
        state.note_scroll(
            0.0,
            60.0,
            TouchPhase::Moved,
            ScrollSource::Wheel,
            ScrollOffset::new(0.0, 60.0),
            start,
        );
        state.note_scroll(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::Wheel,
            ScrollOffset::new(0.0, 60.0),
            start + Duration::from_millis(16),
        );
        pump(&binding, start + Duration::from_millis(16));
        pump(&binding, start + Duration::from_millis(48));

        let controller = state.controller_y.as_ref().expect("attached y controller");
        let boundary = controller.value() as f32;
        let friction_velocity = controller.velocity();
        assert!(
            friction_velocity > 0.0,
            "expected live friction velocity, got {friction_velocity} at value {boundary} with status {:?}",
            controller.status(),
        );
        let spring = Spring::from_response_damping_ratio(0.35, 0.8)
            .expect("valid spring-back configuration");
        state.animate_y_to(0.0, boundary, resolved(AnimationSpec::spring(spring)));

        let spring_velocity = state
            .controller_y
            .as_ref()
            .expect("retained y controller")
            .velocity();
        assert_eq!(spring_velocity, friction_velocity);
    }

    #[test]
    fn anchored_decay_to_spring_retarget_preserves_consumed_origin_and_velocity() {
        let mut state = MomentumState::new(ScrollPhysics::default());
        let start = Instant::now();
        let binding = attach_state(&mut state, start);
        state.note_displacement(0.0, 60.0, TouchPhase::Moved, ScrollSource::Wheel, start);
        state.note_displacement(
            0.0,
            0.0,
            TouchPhase::Ended,
            ScrollSource::Wheel,
            start + Duration::from_millis(16),
        );
        pump(&binding, start + Duration::from_millis(16));
        pump(&binding, start + Duration::from_millis(48));

        let consumed = state
            .take_displacement_updates()
            .y
            .expect("anchored decay produced a local displacement");
        let controller = state.controller_y.as_ref().expect("attached y controller");
        let controller_coordinate = controller.value() as f32;
        let decay_velocity = controller.velocity();
        assert!(
            consumed > 20.0,
            "expected a meaningful decay sample, got {consumed}"
        );
        assert_eq!(consumed, controller_coordinate);
        assert!(decay_velocity > 0.0);

        let correction = -20.0;
        let spring = Spring::from_response_damping_ratio(0.35, 0.8)
            .expect("valid spring-back configuration");
        state.animate_displacement(
            ScrollOffset::new(0.0, correction),
            resolved(AnimationSpec::spring(spring)),
        );

        assert_eq!(
            state.tween_target_y(),
            Some(controller_coordinate + correction),
            "relative spring correction must be translated into the active controller coordinate",
        );
        assert_eq!(
            state
                .controller_y
                .as_ref()
                .expect("retained y controller")
                .velocity(),
            decay_velocity,
            "the spring must inherit the decay's live boundary velocity",
        );

        pump(&binding, start + Duration::from_millis(49));
        pump(&binding, start + Duration::from_millis(50));
        let first_spring_delta = state
            .take_displacement_updates()
            .y
            .expect("spring produced a local displacement");
        assert!(
            first_spring_delta.abs() < 10.0,
            "retarget must emit only the next incremental sample, not replay the already-consumed {controller_coordinate}px origin; got {first_spring_delta}",
        );
    }
}
