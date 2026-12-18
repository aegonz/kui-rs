//! Closed-form UI-sampled animations, activity classes, [`MotionMode`],
//! occlusion gating, and perceptual-step looping (`S-anim`).
//!
//! All animation curves ([`Curve`], [`Track`], [`Spring`], [`LoopSpec`]) are
//! closed-form and sampled at the frame's planned `sample_time` — never
//! `Instant::now()` — with zero heap allocations on steady frames (capacity
//! grows only at registration past the current high-water mark, never on a
//! steady frame).
//!
//! - **One-shot transitions** ([`Track`] and [`Spring`]) settle in finite time
//!   (springs scale their settle threshold by `1.0 / scale`), emit one final
//!   `Props` pass with the exact end value, and remove themselves so an idle
//!   window produces zero frames.
//! - **Mid-flight retargeting** preserves continuity: `Track::retarget` starts
//!   from `old.sample(sample_time)` and `Spring::retarget` preserves both
//!   position and velocity at `sample_time`.
//! - **O(channels) per-node index:** registrations are chained per `NodeId`
//!   via an intrusive doubly-linked list inside the animation table, so lookup,
//!   cancellation, and unmount run in `O(channels of that node)` instead of
//!   scanning the whole table.
//! - **Effective [`MotionMode`]:** combines an OS cap
//!   ([`crate::phase::Phases::set_motion_cap`]) with the app's requested mode
//!   ([`crate::phase::Phases::set_motion_mode`]); the stricter mode always
//!   wins (`Off < Calm < Full`).
//! - **Occlusion and perceptual-step looping:** looping animations are open to
//!   any caller (`Lease::register_loop` / `Lease::register_ambient`), stop 100%
//!   while occluded (`Phases::set_occluded(true)` — zero frames, zero wakes),
//!   keep animating in visible background windows, opt in explicitly to any
//!   no-input idle timeout (`None` by default), sample on every frame drawn for
//!   any reason, and when alone wake only when their picture changes by at
//!   least one perceptual step (`1 / 255` colour/opacity or `0.25` device px).

#![forbid(unsafe_code)]

use std::f64::consts::TAU;
use std::time::{Duration, Instant};

use crate::band::{BandPublish, BandTable};
use crate::layout::Size;
use crate::node::{NodeId, NodeTable};
use crate::paint::Painter;
use crate::phase::DemandClass;
use crate::range::RangeTable;
use kui_records::PaletteEntry;

/// Suggested opt-in duration of user inactivity (30 s) for callers that choose
/// to enable [`crate::phase::Phases::set_ambient_idle_timeout`]. The default
/// idle timeout is `None` (disabled).
pub const DEFAULT_AMBIENT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Safety ceiling on analytical spring settle time so even very lightly damped
/// springs settle in finite time and idle draws zero frames.
const SPRING_MAX_SETTLE_SECS: f64 = 10.0;

/// Sentinel for an empty intrusive per-node animation chain link.
const NONE_LINK: u32 = u32::MAX;

/// Closed-form easing curve for a timed [`Track`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    /// Constant speed (`f(t) = t`).
    Linear,
    /// Decelerating ease-out (`cubic-bezier(0.0, 0.0, 0.58, 1.0)`).
    EaseOut,
    /// Symmetric ease-in-out (`cubic-bezier(0.42, 0.0, 0.58, 1.0)`).
    EaseInOut,
    /// Cubic Bézier curve `[x1, y1, x2, y2]` (CSS `cubic-bezier(x1, y1, x2, y2)`).
    /// Control X coordinates are clamped to `[0.0, 1.0]` for monotonicity.
    CubicBezier([f32; 4]),
    /// Instant jump (`0.0` at `t <= 0.0`, `1.0` for `t > 0.0`).
    Snap,
}

impl Curve {
    /// Standard CSS `ease` curve (`cubic-bezier(0.25, 0.1, 0.25, 1.0)`).
    pub const EASE: Self = Self::CubicBezier([0.25, 0.1, 0.25, 1.0]);

    /// Evaluate the curve at normalized progress `t` in `[0.0, 1.0]`.
    ///
    /// Values `<= 0.0` (or `NaN`) yield `0.0`; values `>= 1.0` yield `1.0`.
    #[must_use]
    pub fn sample(self, t: f32) -> f32 {
        if !t.is_finite() || t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        match self {
            Self::Linear => t,
            Self::EaseOut => sample_cubic_bezier(0.0, 0.0, 0.58, 1.0, t),
            Self::EaseInOut => sample_cubic_bezier(0.42, 0.0, 0.58, 1.0, t),
            Self::CubicBezier([x1, y1, x2, y2]) => sample_cubic_bezier(x1, y1, x2, y2, t),
            Self::Snap => 1.0,
        }
    }
}

/// Evaluate cubic Bézier `(0,0) -> (x1,y1) -> (x2,y2) -> (1,1)` at `x = t`.
fn sample_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let x1 = if x1.is_finite() {
        f64::from(x1.clamp(0.0, 1.0))
    } else {
        0.0
    };
    let x2 = if x2.is_finite() {
        f64::from(x2.clamp(0.0, 1.0))
    } else {
        1.0
    };
    let y1 = if y1.is_finite() { f64::from(y1) } else { 0.0 };
    let y2 = if y2.is_finite() { f64::from(y2) } else { 1.0 };
    let target_x = f64::from(t);

    // Polynomial coefficients for B(u) = ((a*u + b)*u + c)*u.
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;

    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;

    let eval_x = |u: f64| ((ax * u + bx) * u + cx) * u;
    let deriv_x = |u: f64| (3.0 * ax * u + 2.0 * bx) * u + cx;
    let eval_y = |u: f64| ((ay * u + by) * u + cy) * u;

    // Hybrid Newton-Raphson with bracketed bisection fallback: monotonic on
    // [0, 1], converges to < 1e-7 in at most 8 iterations, zero allocations.
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    let mut u = target_x;
    for _ in 0..8 {
        let err = eval_x(u) - target_x;
        if err.abs() < 1e-7 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let slope = deriv_x(u);
        if slope.abs() > 1e-7 {
            let next = u - err / slope;
            if next > lo && next < hi {
                u = next;
                continue;
            }
        }
        u = 0.5 * (lo + hi);
    }
    eval_y(u) as f32
}

/// A closed-form timed one-shot transition from `from` to `to`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Track {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    curve: Curve,
}

impl Track {
    /// Start a timed transition from `from` to `to` at `start` over `duration`
    /// using `curve`.
    #[must_use]
    pub const fn new(from: f32, to: f32, start: Instant, duration: Duration, curve: Curve) -> Self {
        Self {
            from,
            to,
            start,
            duration,
            curve,
        }
    }

    /// An already-settled track fixed at `value`.
    #[must_use]
    pub const fn settled(value: f32, at: Instant) -> Self {
        Self {
            from: value,
            to: value,
            start: at,
            duration: Duration::ZERO,
            curve: Curve::Snap,
        }
    }

    /// Starting value.
    #[must_use]
    pub const fn from(&self) -> f32 {
        self.from
    }

    /// Target end value.
    #[must_use]
    pub const fn to(&self) -> f32 {
        self.to
    }

    /// Planned start instant.
    #[must_use]
    pub const fn start(&self) -> Instant {
        self.start
    }

    /// Transition duration.
    #[must_use]
    pub const fn duration(&self) -> Duration {
        self.duration
    }

    /// Easing curve.
    #[must_use]
    pub const fn curve(&self) -> Curve {
        self.curve
    }

    /// Planned end instant (`start + duration`, saturating at `start` on
    /// overflow).
    #[must_use]
    pub fn end(&self) -> Instant {
        self.start.checked_add(self.duration).unwrap_or(self.start)
    }

    /// Whether the track has reached its exact end value at `at`.
    ///
    /// Uses `checked_duration_since(start) >= duration` so overflow durations
    /// (such as `Duration::MAX`) stay unsettled in agreement with [`Self::sample`].
    #[must_use]
    pub fn is_settled(&self, at: Instant) -> bool {
        self.duration.is_zero()
            || self.from == self.to
            || at
                .checked_duration_since(self.start)
                .is_some_and(|elapsed| elapsed >= self.duration)
    }

    /// Sample the track at the planned frame time `at`.
    ///
    /// Returns exact `from` for `at <= start` (unless `duration` is zero, in
    /// which case it returns `to`) and exact `to` once `at >= start + duration`.
    #[must_use]
    pub fn sample(&self, at: Instant) -> f32 {
        if self.duration.is_zero() || self.from == self.to {
            return self.to;
        }
        let Some(elapsed) = at.checked_duration_since(self.start) else {
            return self.from;
        };
        if elapsed >= self.duration {
            return self.to;
        }
        let total = self.duration.as_secs_f64();
        let t = (elapsed.as_secs_f64() / total) as f32;
        let eased = self.curve.sample(t);
        self.from + (self.to - self.from) * eased
    }

    /// Retarget mid-flight to `to` starting at `at`, preserving C0 continuity
    /// via `from = old.sample(at)`.
    pub fn retarget(&mut self, to: f32, at: Instant, duration: Duration, curve: Curve) {
        let from = self.sample(at);
        *self = Self::new(from, to, at, duration, curve);
    }

    /// Snap immediately to the exact target end value (used by
    /// [`MotionMode::Off`]).
    pub const fn snap(&mut self) {
        self.from = self.to;
        self.duration = Duration::ZERO;
        self.curve = Curve::Snap;
    }
}

/// Physical parameters of a closed-form damped harmonic [`Spring`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringConfig {
    /// Spring stiffness `k` (in `1 / s^2` per unit mass; non-finite or `<= 0`
    /// falls back to `380.0`).
    pub stiffness: f32,
    /// Viscous damping `c` (in `1 / s` per unit mass; non-finite or `<= 0`
    /// falls back to critical damping `2 * sqrt(k * m)`).
    pub damping: f32,
    /// Mass `m` (positive; non-finite or `<= 1e-4` falls back to `1.0`).
    pub mass: f32,
    /// Settle tolerance in device pixels (logical tolerance is
    /// `settle_px / scale.max(1.0)`).
    pub settle_px: f32,
}

impl SpringConfig {
    /// Snappy, near-critically-damped UI spring (`stiffness = 380`,
    /// `damping = 39`, `zeta ≈ 1.0003`).
    pub const SNAPPY: Self = Self {
        stiffness: 380.0,
        damping: 39.0,
        mass: 1.0,
        settle_px: 0.5,
    };

    /// Gentle, lightly underdamped UI spring (`stiffness = 220`, `damping = 24`).
    pub const GENTLE: Self = Self {
        stiffness: 220.0,
        damping: 24.0,
        mass: 1.0,
        settle_px: 0.5,
    };

    /// Unit-mass spring with `stiffness` and `damping`, settling at `0.5 / scale`
    /// logical points.
    #[must_use]
    pub const fn new(stiffness: f32, damping: f32) -> Self {
        Self {
            stiffness,
            damping,
            mass: 1.0,
            settle_px: 0.5,
        }
    }

    /// Return this config with device-pixel settle threshold `settle_px`.
    #[must_use]
    pub const fn with_settle_px(mut self, settle_px: f32) -> Self {
        self.settle_px = settle_px;
        self
    }

    fn sanitized(self) -> (f64, f64, f64, f64) {
        let m = if self.mass.is_finite() && self.mass > 1e-4 {
            f64::from(self.mass)
        } else {
            1.0
        };
        let k = if self.stiffness.is_finite() && self.stiffness > 0.0 {
            f64::from(self.stiffness)
        } else {
            380.0
        };
        let c = if self.damping.is_finite() && self.damping > 0.0 {
            f64::from(self.damping)
        } else {
            2.0 * (k * m).sqrt()
        };
        let px = if self.settle_px.is_finite() && self.settle_px > 0.0 {
            f64::from(self.settle_px)
        } else {
            0.5
        };
        (k, c, m, px)
    }
}

impl Default for SpringConfig {
    fn default() -> Self {
        Self::SNAPPY
    }
}

/// Closed-form analytical spring carrying start stamp, initial position and
/// velocity in logical points, target, and [`SpringConfig`].
///
/// The settle threshold scales by `1.0 / scale` (half a device pixel by
/// default) so high-DPI displays settle tightly without infinite drift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    start: Instant,
    initial_pos: f32,
    initial_vel: f32,
    target: f32,
    config: SpringConfig,
}

impl Spring {
    /// Start a spring at `start` from `(initial_pos, initial_vel)` toward
    /// `target` in logical points.
    #[must_use]
    pub const fn new(
        initial_pos: f32,
        initial_vel: f32,
        target: f32,
        start: Instant,
        config: SpringConfig,
    ) -> Self {
        Self {
            start,
            initial_pos,
            initial_vel,
            target,
            config,
        }
    }

    /// An already-settled spring resting at `target`.
    #[must_use]
    pub const fn settled(target: f32, at: Instant, config: SpringConfig) -> Self {
        Self {
            start: at,
            initial_pos: target,
            initial_vel: 0.0,
            target,
            config,
        }
    }

    /// Target value in logical points.
    #[must_use]
    pub const fn target(&self) -> f32 {
        self.target
    }

    /// Start instant.
    #[must_use]
    pub const fn start(&self) -> Instant {
        self.start
    }

    /// Spring physical constants.
    #[must_use]
    pub const fn config(&self) -> SpringConfig {
        self.config
    }

    /// Logical-point settle epsilon for `scale` (`settle_px / scale.max(1.0)`).
    #[must_use]
    pub fn settle_threshold(&self, scale: f32) -> f32 {
        let (_, _, _, px) = self.config.sanitized();
        let s = if scale.is_finite() && scale > 0.0 {
            f64::from(scale.max(1.0))
        } else {
            1.0
        };
        (px / s) as f32
    }

    /// Analytical `(displacement, velocity, decay_envelope)` relative to
    /// `target` at elapsed seconds `elapsed >= 0`.
    fn eval_raw(&self, stiffness: f64, damping: f64, mass: f64, elapsed: f64) -> (f64, f64, f64) {
        let x0 = f64::from(self.initial_pos) - f64::from(self.target);
        let v0 = f64::from(self.initial_vel);
        let wn = (stiffness / mass).sqrt();
        let zeta = damping / (2.0 * (stiffness * mass).sqrt());

        if (zeta - 1.0).abs() < 1e-6 {
            let coeff_b = v0 + wn * x0;
            let exp_decay = (-wn * elapsed).exp();
            let disp = (x0 + coeff_b * elapsed) * exp_decay;
            let vel = (coeff_b - wn * (x0 + coeff_b * elapsed)) * exp_decay;
            let env = (x0.abs() + coeff_b.abs() * elapsed) * exp_decay;
            (disp, vel, env)
        } else if zeta < 1.0 {
            let wd = wn * (1.0 - zeta * zeta).sqrt();
            let coeff_a = x0;
            let coeff_b = (v0 + zeta * wn * x0) / wd;
            let decay = (-zeta * wn * elapsed).exp();
            let (sin_wt, cos_wt) = (wd * elapsed).sin_cos();
            let disp = decay * (coeff_a * cos_wt + coeff_b * sin_wt);
            let vel = decay
                * ((-zeta * wn * coeff_a + wd * coeff_b) * cos_wt
                    + (-zeta * wn * coeff_b - wd * coeff_a) * sin_wt);
            let amp = coeff_a.hypot(coeff_b);
            let env = decay * amp;
            (disp, vel, env)
        } else {
            let root_disc = (zeta * zeta - 1.0).sqrt();
            let r1 = -wn * (zeta - root_disc);
            let r2 = -wn * (zeta + root_disc);
            let c1 = (v0 - r2 * x0) / (r1 - r2);
            let c2 = x0 - c1;
            let e1 = (r1 * elapsed).exp();
            let e2 = (r2 * elapsed).exp();
            let disp = c1 * e1 + c2 * e2;
            let vel = c1 * r1 * e1 + c2 * r2 * e2;
            let env = c1.abs() * e1 + c2.abs() * e2;
            (disp, vel, env)
        }
    }

    /// Evaluate `(position, velocity, settled)` in a single analytical pass.
    fn eval_at(&self, at: Instant, scale: f32) -> (f32, f32, bool) {
        let (stiffness, damping, mass, px) = self.config.sanitized();
        let scale_f64 = if scale.is_finite() && scale > 0.0 {
            f64::from(scale.max(1.0))
        } else {
            1.0
        };
        let eps = px / scale_f64;
        let wn = (stiffness / mass).sqrt();
        let vel_eps = eps * wn.max(1.0);
        let x0 = f64::from(self.initial_pos) - f64::from(self.target);
        let v0 = f64::from(self.initial_vel);
        if x0.abs() <= eps && v0.abs() <= vel_eps {
            return (self.target, 0.0, true);
        }
        let Some(elapsed) = at.checked_duration_since(self.start) else {
            return (self.initial_pos, self.initial_vel, false);
        };
        let secs = elapsed.as_secs_f64();
        if secs >= SPRING_MAX_SETTLE_SECS {
            return (self.target, 0.0, true);
        }
        let (dx, vel, env) = self.eval_raw(stiffness, damping, mass, secs);
        if env <= eps && vel.abs() <= vel_eps {
            (self.target, 0.0, true)
        } else {
            ((f64::from(self.target) + dx) as f32, vel as f32, false)
        }
    }

    /// Whether the spring has settled within `1 / scale` logical points at `at`.
    ///
    /// Uses the analytical decay envelope so an underdamped spring passing
    /// through `target` with high velocity never settles prematurely, while
    /// once settled it remains monotonically settled for all later instants.
    #[must_use]
    pub fn is_settled(&self, at: Instant, scale: f32) -> bool {
        self.eval_at(at, scale).2
    }

    /// Sample `(position, velocity)` in logical points at planned time `at` and
    /// device scale `scale`. Returns exact `(target, 0.0)` once settled.
    #[must_use]
    pub fn sample(&self, at: Instant, scale: f32) -> (f32, f32) {
        let (pos, vel, _) = self.eval_at(at, scale);
        (pos, vel)
    }

    /// Sample logical position at planned time `at` and device scale `scale`.
    #[must_use]
    pub fn position(&self, at: Instant, scale: f32) -> f32 {
        self.sample(at, scale).0
    }

    /// Retarget mid-flight to `to` at `at`, preserving both position and
    /// velocity (C1 continuity).
    pub fn retarget(&mut self, to: f32, at: Instant, scale: f32) {
        let (pos, vel) = self.sample(at, scale);
        self.start = at;
        self.initial_pos = pos;
        self.initial_vel = vel;
        self.target = to;
    }

    /// Snap immediately to `(target, 0.0)` (used by [`MotionMode::Off`]).
    pub const fn snap(&mut self) {
        self.initial_pos = self.target;
        self.initial_vel = 0.0;
    }
}

/// Perceptual change threshold at which a closed-form looping animation earns
/// a vsync wake of its own when nothing else drives frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PerceptualQuantum {
    /// One 8-bit opacity or colour-channel step (`1.0 / 255.0`).
    Color8Bit,
    /// One quarter of a device pixel (`0.25 / scale.max(1.0)` logical points).
    QuarterDevicePx,
    /// Custom positive value delta in the loop's own units.
    Custom(f32),
}

impl PerceptualQuantum {
    /// Resolve the quantum in the loop's units at window device scale `scale`.
    #[must_use]
    pub fn resolved(self, scale: f32) -> f64 {
        match self {
            Self::Color8Bit => 1.0 / 255.0,
            Self::QuarterDevicePx => {
                let s = if scale.is_finite() && scale > 1.0 {
                    f64::from(scale)
                } else {
                    1.0
                };
                0.25 / s
            }
            Self::Custom(q) => {
                if q.is_finite() && q > 0.0 {
                    f64::from(q)
                } else {
                    1.0 / 255.0
                }
            }
        }
    }
}

/// Closed-form periodic waveform for a looping animation registered via
/// [`crate::phase::Lease::register_loop`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LoopWave {
    /// Smooth cosine oscillation from `from` at phase `0` to `to` at phase
    /// `0.5` and back to `from` at phase `1.0`.
    Cosine {
        /// Value at phase `0.0` (and `1.0`).
        from: f32,
        /// Value at phase `0.5`.
        to: f32,
    },
    /// Linear ramp `from -> to` over `[0, 0.5)` and `to -> from` over
    /// `[0.5, 1.0)`.
    Triangle {
        /// Value at phase `0.0`.
        from: f32,
        /// Value at phase `0.5`.
        to: f32,
    },
    /// Linear ramp `from -> to` over `[0, 1.0)` wrapping back to `from`.
    Sawtooth {
        /// Value at phase `0.0`.
        from: f32,
        /// Limit value approaching phase `1.0`.
        to: f32,
    },
    /// Discrete two-state toggle: `from` on `[0, duty)` and `to` on
    /// `[duty, 1.0)`.
    Blink {
        /// First-half value.
        from: f32,
        /// Second-half value.
        to: f32,
        /// Fraction of the period spent at `from`, clamped to `[0.0, 1.0]`.
        duty: f32,
    },
}

/// Specification of a closed-form looping animation paced by visible change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoopSpec {
    /// Periodic waveform shape and endpoints.
    pub wave: LoopWave,
    /// Full cycle period (must be non-zero).
    pub period: Duration,
    /// Smallest value change that visibly alters a pixel.
    pub quantum: PerceptualQuantum,
}

impl LoopSpec {
    /// Create a closed-form looping animation specification.
    #[must_use]
    pub const fn new(wave: LoopWave, period: Duration, quantum: PerceptualQuantum) -> Self {
        Self {
            wave,
            period,
            quantum,
        }
    }

    /// Evaluate the unquantized loop value at `elapsed` since `phase_origin`.
    ///
    /// Reduces `elapsed` modulo `period` in exact `u128` nanoseconds before
    /// narrowing to `f64`/`f32`, so long uptimes never lose phase precision.
    #[must_use]
    pub fn sample(&self, elapsed: Duration) -> f32 {
        self.sample_f64(elapsed) as f32
    }

    /// Evaluate the loop value quantized to [`Self::quantum`] at window device
    /// `scale`.
    ///
    /// Because [`Self::next_change_after`] solves for the exact quantization
    /// boundary `(k ± 0.5) * q`, every skipped vsync before the next wake
    /// produces the exact same quantized output as the last drawn frame, so
    /// incremental and `FULL` frames match bit-for-bit.
    #[must_use]
    pub fn sample_quantized(&self, elapsed: Duration, scale: f32) -> f32 {
        let q = self.quantum.resolved(scale);
        quantize_f64(self.sample_f64(elapsed), q) as f32
    }

    fn sample_f64(&self, elapsed: Duration) -> f64 {
        let period_ns = self.period.as_nanos();
        if period_ns == 0 {
            return f64::from(match self.wave {
                LoopWave::Cosine { from, .. }
                | LoopWave::Triangle { from, .. }
                | LoopWave::Sawtooth { from, .. }
                | LoopWave::Blink { from, .. } => from,
            });
        }
        let rem_ns = elapsed.as_nanos() % period_ns;
        self.sample_rem_f64(rem_ns, period_ns)
    }

    fn sample_rem_f64(&self, rem_ns: u128, period_ns: u128) -> f64 {
        let phase = (rem_ns as f64) / (period_ns as f64);
        match self.wave {
            LoopWave::Cosine { from, to } => {
                let mid = 0.5 * (f64::from(from) + f64::from(to));
                let half = 0.5 * (f64::from(to) - f64::from(from));
                mid - half * (TAU * phase).cos()
            }
            LoopWave::Triangle { from, to } => {
                let u = if phase < 0.5 {
                    2.0 * phase
                } else {
                    2.0 * (1.0 - phase)
                };
                f64::from(from) + (f64::from(to) - f64::from(from)) * u
            }
            LoopWave::Sawtooth { from, to } => {
                f64::from(from) + (f64::from(to) - f64::from(from)) * phase
            }
            LoopWave::Blink { from, to, duty } => {
                if period_ns < 2 {
                    return f64::from(from);
                }
                let d = if duty.is_finite() {
                    f64::from(duty.clamp(0.0, 1.0))
                } else {
                    0.5
                };
                if d <= 0.0 {
                    return f64::from(to);
                }
                if d >= 1.0 {
                    return f64::from(from);
                }
                let edge_ns = ((d * (period_ns as f64)).round() as u128).clamp(1, period_ns - 1);
                if rem_ns < edge_ns {
                    f64::from(from)
                } else {
                    f64::from(to)
                }
            }
        }
    }

    /// Exact smallest positive duration `dt` after `elapsed` at which the
    /// quantized value crosses a quantization boundary `(k ± 0.5) * q` into a
    /// different bucket, or `None` if the waveform stays within a single
    /// quantization bucket forever.
    #[must_use]
    pub fn next_change_after(&self, elapsed: Duration, scale: f32) -> Option<Duration> {
        let period_ns = self.period.as_nanos();
        if period_ns == 0 {
            return None;
        }
        let rem_ns = elapsed.as_nanos() % period_ns;
        let phase = (rem_ns as f64) / (period_ns as f64);
        let quantum = self.quantum.resolved(scale);
        let v0 = self.sample_rem_f64(rem_ns, period_ns);
        let k0 = bucket_f64(v0, quantum);
        if bucket_f64(
            self.sample_rem_f64((rem_ns + 1) % period_ns, period_ns),
            quantum,
        ) != k0
        {
            return Some(Duration::from_nanos(1));
        }
        let edges = [(k0 as f64 - 0.5) * quantum, (k0 as f64 + 0.5) * quantum];

        match self.wave {
            LoopWave::Cosine { from, to } => {
                self.next_cosine_crossing(from, to, phase, rem_ns, period_ns, quantum, k0, edges)
            }
            LoopWave::Triangle { from, to } => {
                self.next_triangle_crossing(from, to, phase, rem_ns, period_ns, quantum, k0, edges)
            }
            LoopWave::Sawtooth { from, to } => {
                self.next_sawtooth_crossing(from, to, phase, rem_ns, period_ns, quantum, k0, edges)
            }
            LoopWave::Blink { from, to, duty } => {
                next_blink_crossing(from, to, duty, rem_ns, period_ns, quantum)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot solver: plain scalars beat a per-call context struct"
    )]
    fn next_cosine_crossing(
        &self,
        from: f32,
        to: f32,
        phase: f64,
        rem_ns: u128,
        period_ns: u128,
        quantum: f64,
        k0: i64,
        edges: [f64; 2],
    ) -> Option<Duration> {
        let lo = f64::from(from);
        let hi = f64::from(to);
        if !lo.is_finite() || !hi.is_finite() || bucket_f64(lo, quantum) == bucket_f64(hi, quantum)
        {
            return None;
        }
        let mid = 0.5 * (lo + hi);
        let half = 0.5 * (hi - lo);
        if half == 0.0 {
            return None;
        }
        let theta0 = TAU * phase;
        let mut candidates = [f64::INFINITY; 8];
        let mut count = 0usize;
        for edge in edges {
            let cos_target = (mid - edge) / half;
            if (-1.0..=1.0).contains(&cos_target) {
                let a1 = cos_target.acos();
                let a2 = TAU - a1;
                for th in [a1, a2, a1 + TAU, a2 + TAU] {
                    if th > theta0 {
                        candidates[count] = (th - theta0) / TAU;
                        count += 1;
                        break;
                    }
                }
                for th in [a2, a1 + TAU, a2 + TAU] {
                    if th > theta0 && count < candidates.len() {
                        candidates[count] = (th - theta0) / TAU;
                        count += 1;
                        break;
                    }
                }
            }
        }
        self.earliest_crossing_from_dphases(
            &mut candidates[..count],
            rem_ns,
            period_ns,
            quantum,
            k0,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot solver: plain scalars beat a per-call context struct"
    )]
    fn next_triangle_crossing(
        &self,
        from: f32,
        to: f32,
        phase: f64,
        rem_ns: u128,
        period_ns: u128,
        quantum: f64,
        k0: i64,
        edges: [f64; 2],
    ) -> Option<Duration> {
        let lo = f64::from(from);
        let hi = f64::from(to);
        let span = hi - lo;
        if !lo.is_finite()
            || !hi.is_finite()
            || span == 0.0
            || bucket_f64(lo, quantum) == bucket_f64(hi, quantum)
        {
            return None;
        }
        let mut candidates = [f64::INFINITY; 8];
        let mut count = 0usize;
        for edge in edges {
            let frac = (edge - lo) / span;
            if (0.0..=1.0).contains(&frac) {
                let p1 = 0.5 * frac;
                let p2 = 1.0 - 0.5 * frac;
                for cand in [p1, p2, p1 + 1.0, p2 + 1.0] {
                    if cand > phase && count < candidates.len() {
                        candidates[count] = cand - phase;
                        count += 1;
                    }
                }
            }
        }
        self.earliest_crossing_from_dphases(
            &mut candidates[..count],
            rem_ns,
            period_ns,
            quantum,
            k0,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot solver: plain scalars beat a per-call context struct"
    )]
    fn next_sawtooth_crossing(
        &self,
        from: f32,
        to: f32,
        phase: f64,
        rem_ns: u128,
        period_ns: u128,
        quantum: f64,
        k0: i64,
        edges: [f64; 2],
    ) -> Option<Duration> {
        let lo = f64::from(from);
        let hi = f64::from(to);
        let span = hi - lo;
        if !lo.is_finite()
            || !hi.is_finite()
            || span == 0.0
            || bucket_f64(lo, quantum) == bucket_f64(hi, quantum)
        {
            return None;
        }
        let mut candidates = [f64::INFINITY; 4];
        let mut count = 0usize;
        for edge in edges {
            let pos = (edge - lo) / span;
            if pos > phase && pos < 1.0 {
                candidates[count] = pos - phase;
                count += 1;
            }
        }
        let continuous = self.earliest_crossing_from_dphases(
            &mut candidates[..count],
            rem_ns,
            period_ns,
            quantum,
            k0,
        );
        // Wrap discontinuity at phase == 1.0 jumps back to `from`.
        let wrap = if bucket_f64(lo, quantum) != k0 {
            let dt_ns = (period_ns - rem_ns).max(1);
            Some(Duration::from_nanos(
                u64::try_from(dt_ns).unwrap_or(u64::MAX),
            ))
        } else {
            None
        };
        match (continuous, wrap) {
            (Some(first), Some(second)) => Some(first.min(second)),
            (first, second) => first.or(second),
        }
    }

    fn earliest_crossing_from_dphases(
        &self,
        dphases: &mut [f64],
        rem_ns: u128,
        period_ns: u128,
        quantum: f64,
        k0: i64,
    ) -> Option<Duration> {
        dphases.sort_by(f64::total_cmp);
        let mut tried = false;
        for &dphase in dphases.iter() {
            if !dphase.is_finite() || !(0.0..=1.0 + 1e-12).contains(&dphase) {
                continue;
            }
            tried = true;
            let approx = (dphase * (period_ns as f64)).ceil().max(1.0);
            let mut dt = if approx >= period_ns as f64 {
                period_ns
            } else {
                approx as u128
            };
            // Back off up to 4 ns if ceil overshot the exact integer-ns crossing.
            for _ in 0..4 {
                if dt > 1
                    && bucket_f64(
                        self.sample_rem_f64((rem_ns + dt - 1) % period_ns, period_ns),
                        quantum,
                    ) != k0
                {
                    dt -= 1;
                } else {
                    break;
                }
            }
            // Nudge forward up to 8 ns if f64 rounding landed 1 ULP before the edge.
            let mut crossed = bucket_f64(
                self.sample_rem_f64((rem_ns + dt) % period_ns, period_ns),
                quantum,
            ) != k0;
            if !crossed {
                for _ in 0..8 {
                    if dt >= period_ns {
                        break;
                    }
                    dt += 1;
                    if bucket_f64(
                        self.sample_rem_f64((rem_ns + dt) % period_ns, period_ns),
                        quantum,
                    ) != k0
                    {
                        crossed = true;
                        break;
                    }
                }
            }
            if crossed {
                return Some(Duration::from_nanos(
                    u64::try_from(dt.max(1)).unwrap_or(u64::MAX),
                ));
            }
        }
        // Review M2: every caller has already checked that the endpoints sit
        // in different buckets, so an in-range candidate that no nudge could
        // verify (`acos` is ill-conditioned near a peak) is a real crossing we
        // failed to place. Wake on the next refresh rather than sleeping until
        // some other frame draws.
        tried.then_some(Duration::from_nanos(1))
    }
}

fn next_blink_crossing(
    from: f32,
    to: f32,
    duty: f32,
    rem_ns: u128,
    period_ns: u128,
    quantum: f64,
) -> Option<Duration> {
    if period_ns < 2 {
        return None;
    }
    let lo = f64::from(from);
    let hi = f64::from(to);
    let frac = if duty.is_finite() {
        f64::from(duty.clamp(0.0, 1.0))
    } else {
        0.5
    };
    if !lo.is_finite()
        || !hi.is_finite()
        || bucket_f64(lo, quantum) == bucket_f64(hi, quantum)
        || frac <= 0.0
        || frac >= 1.0
    {
        return None;
    }
    let edge_ns = ((frac * (period_ns as f64)).round() as u128).clamp(1, period_ns - 1);
    let dt_ns = if rem_ns < edge_ns {
        edge_ns - rem_ns
    } else {
        period_ns - rem_ns
    };
    Some(Duration::from_nanos(
        u64::try_from(dt_ns.max(1)).unwrap_or(u64::MAX),
    ))
}

fn bucket_f64(raw: f64, q: f64) -> i64 {
    if q.is_finite() && q > 0.0 {
        (raw / q).round() as i64
    } else {
        0
    }
}

fn quantize_f64(raw: f64, q: f64) -> f64 {
    if q.is_finite() && q > 0.0 {
        (raw / q).round() * q
    } else {
        raw
    }
}

/// Single swappable loop-pacing policy function: given a looping animation's
/// optional closed-form [`LoopSpec`], its `phase_origin`, the planned time
/// `last_drawn_at` it was last sampled at, and window device `scale`, returns
/// the earliest planned `Instant` at which the loop earns a frame of its own
/// (`None` if its picture will never perceptually change).
///
/// - Closed-form [`LoopSpec`] loops wake strictly on perceptual steps
///   (`|f(t) - f(last_drawn_at)| >= quantum`).
/// - Opaque custom loops (`spec: None`, registered via `register_ambient`) have
///   no fixed 33 ms / 67 ms cap and earn the next display refresh.
fn loop_next_wake_policy(
    spec: Option<LoopSpec>,
    phase_origin: Instant,
    last_drawn_at: Instant,
    scale: f32,
) -> Option<Instant> {
    let Some(spec) = spec else {
        return Some(last_drawn_at);
    };
    let elapsed = last_drawn_at.saturating_duration_since(phase_origin);
    let dt = spec.next_change_after(elapsed, scale)?;
    Some(last_drawn_at.checked_add(dt).unwrap_or(last_drawn_at))
}

/// Activity class of an animation registration in `kui-core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Activity {
    /// Looping ambient animation (pulse, caret blink, drift): paced by visible
    /// change up to native refresh while visible, suppressed under
    /// [`MotionMode::Calm`] and [`MotionMode::Off`], stopped 100% while
    /// occluded, and optionally paused after an opt-in idle timeout.
    Ambient,
    /// Finite one-shot polish transition: runs at full refresh under
    /// [`MotionMode::Full`] and [`MotionMode::Calm`], snapped to end under
    /// [`MotionMode::Off`].
    Decorative,
    /// Purposeful motion essential to user action: runs at full refresh under
    /// [`MotionMode::Full`] and [`MotionMode::Calm`]; one-shots snap under
    /// [`MotionMode::Off`].
    Essential,
}

/// How much motion plays in a window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MotionMode {
    /// Play all Essential, Decorative, and Ambient animations.
    #[default]
    Full,
    /// Play Essential and Decorative one-shots; suppress Ambient (rest state).
    Calm,
    /// Snap one-shots immediately to their exact end value and suppress
    /// Decorative and Ambient motion.
    Off,
}

impl MotionMode {
    /// Return the stricter of two motion modes (`Off < Calm < Full`).
    #[must_use]
    pub const fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::Off, _) | (_, Self::Off) => Self::Off,
            (Self::Calm, _) | (_, Self::Calm) => Self::Calm,
            (Self::Full, Self::Full) => Self::Full,
        }
    }
}

/// A live one-shot animation value stored in a window's animation table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimValue {
    /// A closed-form timed [`Track`].
    Track(Track),
    /// A closed-form analytical [`Spring`].
    Spring(Spring),
}

impl AnimValue {
    #[must_use]
    pub fn sample(&self, at: Instant, scale: f32) -> (f32, f32) {
        match self {
            Self::Track(track) => (track.sample(at), 0.0),
            Self::Spring(spring) => spring.sample(at, scale),
        }
    }

    #[must_use]
    pub fn target(&self) -> f32 {
        match self {
            Self::Track(track) => track.to(),
            Self::Spring(spring) => spring.target(),
        }
    }

    #[must_use]
    pub fn is_settled(&self, at: Instant, scale: f32) -> bool {
        match self {
            Self::Track(track) => track.is_settled(at),
            Self::Spring(spring) => spring.is_settled(at, scale),
        }
    }

    pub const fn snap(&mut self) {
        match self {
            Self::Track(track) => track.snap(),
            Self::Spring(spring) => spring.snap(),
        }
    }

    #[must_use]
    pub const fn start(&self) -> Instant {
        match self {
            Self::Track(track) => track.start,
            Self::Spring(spring) => spring.start,
        }
    }
}

/// A one-shot's motion without its start (review N3): what a lease stages
/// for the next frame to stamp.
#[derive(Debug, Clone, Copy)]
enum PendingShot {
    Track {
        from: f32,
        to: f32,
        duration: Duration,
        curve: Curve,
    },
    Spring {
        pos: f32,
        vel: f32,
        to: f32,
        config: SpringConfig,
    },
}

impl PendingShot {
    /// The value and velocity it shows at its own start.
    const fn at_start(&self) -> (f32, f32) {
        match *self {
            Self::Track { from, .. } => (from, 0.0),
            Self::Spring { pos, vel, .. } => (pos, vel),
        }
    }

    /// The motion started at `at`; `seed` (position, velocity) replaces the
    /// staged start when the shot retargets a live motion.
    const fn stamp(self, at: Instant, seed: Option<(f32, f32)>) -> AnimValue {
        match self {
            Self::Track {
                from,
                to,
                duration,
                curve,
            } => {
                let from = match seed {
                    Some((pos, _)) => pos,
                    None => from,
                };
                AnimValue::Track(Track::new(from, to, at, duration, curve))
            }
            Self::Spring {
                pos,
                vel,
                to,
                config,
            } => {
                let (pos, vel) = match seed {
                    Some(seed) => seed,
                    None => (pos, vel),
                };
                AnimValue::Spring(Spring::new(pos, vel, to, at, config))
            }
        }
    }
}

/// The record of one staged one-shot (review N3): its key and, when it
/// retargets a running motion, that motion, sampled at the stamping frame's
/// time for the seed. An entry names its record by `slot`, so a record whose
/// entry was cancelled, unmounted or registered again is skipped.
#[derive(Debug, Clone, Copy)]
struct Staged {
    node: NodeId,
    channel: u16,
    seed: Option<AnimValue>,
}

#[derive(Debug, Clone, Copy)]
enum AnimKind {
    OneShot {
        value: AnimValue,
    },
    /// A one-shot staged through a lease with no start time (review N3):
    /// the next sampled frame's `prepare_props` stamps it with that frame's
    /// sample time. `slot` is its record in `AnimTable::staged`; `snap`
    /// stamps it at its end value (staged under effective `Off` or while
    /// occluded, or covered before its frame).
    Pending {
        shot: PendingShot,
        slot: u32,
        snap: bool,
    },
    Ambient {
        phase_origin: Instant,
        spec: Option<LoopSpec>,
        /// `true` once the rest state has been delivered by `Props` after
        /// pausing (so paused ambient demands zero frames).
        paused_rest_written: bool,
        /// `true` for the first frame after registration or resume so the node
        /// always runs once immediately.
        needs_initial: bool,
        /// Earliest planned `Instant` at which this loop earns a frame of its
        /// own (`None` before initial draw or if sub-perceptual).
        next_due: Option<Instant>,
        /// `true` while the owning node is clipped or scrolled out of view
        /// (Batch 11 point 3 / N6: culled loops request zero frames).
        culled: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct AnimEntry {
    node: NodeId,
    channel: u16,
    activity: Activity,
    prev_for_node: u32,
    next_for_node: u32,
    /// A one-shot whose node is hidden by an ancestor's Measure (F-622):
    /// it asks for no frame, and a staged one snaps. It is not sampled,
    /// written or retired until the node is shown, even once it has ended
    /// (F-627). Always `false` for a loop, which culls itself through
    /// [`AnimKind::Ambient`]'s `culled`.
    hidden: bool,
    kind: AnimKind,
}

/// The one start-stamping rule (`w-design` ruling 9): a motion the core
/// stamps (a staged one-shot, an unstamped palette fade) starts one refresh
/// period before the frame that first samples it, so that frame already
/// shows progress, never the old value.
///
/// A fixed 120 Hz period (`8_333_333 ns`), not the display's (review S4
/// item 5): the frame's target (`FrameDelta::target`, a `PresentTime`)
/// carries only `host_ns`, no period, so there is nothing to read it from.
/// `AC1` replaces it with the real period, here, for both tables.
pub(crate) const FIRST_FRAME_LEAD: Duration = Duration::from_nanos(8_333_333);

/// Header for one active, disjoint palette-range cross-fade `[first, end)`
/// (`Activity::Decorative`). Endpoint premultiplied colors live at indices
/// `[first..end]` in [`PaletteFades::from`] and [`PaletteFades::to`].
#[derive(Debug, Clone, Copy)]
struct PaletteFadeHeader {
    first: u16,
    end: u32,
    /// Anchored start instant (`t - FIRST_FRAME_LEAD` on the first sampled
    /// frame that steps this fade, so idle windows never snap on wakeup and
    /// frame 1 already shows progress).
    start: Option<Instant>,
    duration: Duration,
    curve: Curve,
}

/// The palette slots a theme's blocks use, from slot 0.
///
/// kui-widgets' `APP_SLOTS`, the first an app's own colours take, equals
/// it. Palette fades reserve this many slots when they first start, so a
/// fade of a theme block never grows their mirror; a fade above it (an
/// app's slot) does once.
pub const PALETTE_FADE_SLOTS: u16 = 1_024;

/// Cold, lazily-allocated slot-indexed palette cross-fade table owned inside
/// [`AnimTable`].
///
/// Invariant: every header in `active` has `u32::from(h.first) < h.end`, and
/// all headers in `active` are pairwise disjoint. Because `from` and `to` are
/// indexed directly by palette slot, trimming and middle-splitting active
/// ranges are pure header edits with zero data copies and zero allocations.
#[derive(Debug)]
struct PaletteFades {
    active: Vec<PaletteFadeHeader>,
    from: Vec<PaletteEntry>,
    to: Vec<PaletteEntry>,
}

impl PaletteFades {
    /// Pre-reserved headers: a theme fade starts at most three ambient
    /// blocks (chrome, accent and its catalogs' colours) and one per fixed
    /// block, 53 at most below [`PALETTE_FADE_SLOTS`], with room for splits.
    const INITIAL_HEADERS: usize = 64;
    /// Pre-reserved slot mirror: every theme slot (1,024 slots = 16 KiB per
    /// `Vec`).
    const INITIAL_SLOTS: usize = PALETTE_FADE_SLOTS as usize;

    fn new() -> Self {
        Self {
            active: Vec::with_capacity(Self::INITIAL_HEADERS),
            from: vec![PaletteEntry::default(); Self::INITIAL_SLOTS],
            to: vec![PaletteEntry::default(); Self::INITIAL_SLOTS],
        }
    }

    fn ensure_slots(&mut self, end: usize) {
        if self.from.len() < end {
            self.from.resize(end, PaletteEntry::default());
            self.to.resize(end, PaletteEntry::default());
        }
    }

    #[cfg(debug_assertions)]
    fn assert_disjoint(&self) {
        for (idx, a) in self.active.iter().enumerate() {
            let a_start = u32::from(a.first);
            debug_assert!(a_start < a.end, "palette fade header must be non-empty");
            for b in &self.active[idx + 1..] {
                let b_start = u32::from(b.first);
                debug_assert!(
                    a.end <= b_start || b.end <= a_start,
                    "palette fade headers must stay pairwise disjoint: [{a_start}..{}) vs [{b_start}..{})",
                    a.end,
                    b.end,
                );
            }
        }
    }

    /// Remove, trim, or split every active header overlapping `[req_start, req_end)`.
    ///
    /// Correctness relies on the pairwise-disjoint invariant: at most one
    /// active header can strictly contain `[req_start, req_end)` and trigger a
    /// middle split, and the pushed right-tail header sits strictly past
    /// `req_end` so `orig_len - removed` visits every pre-existing header once.
    fn remove_or_trim_overlap(&mut self, req_start: u32, req_end: u32) {
        let mut i = 0;
        let mut removed = 0usize;
        let orig_len = self.active.len();
        while i < orig_len - removed {
            let h = self.active[i];
            let f_start = u32::from(h.first);
            let f_end = h.end;
            if f_end <= req_start || f_start >= req_end {
                i += 1;
                continue;
            }
            let ov_start = req_start.max(f_start);
            let ov_end = req_end.min(f_end);
            if ov_start == f_start && ov_end == f_end {
                self.active.swap_remove(i);
                removed += 1;
                continue;
            }
            if ov_start == f_start {
                self.active[i].first = ov_end as u16;
                i += 1;
                continue;
            }
            if ov_end == f_end {
                self.active[i].end = ov_start;
                i += 1;
                continue;
            }
            // Middle split: keep left half in place and append right tail
            // (endpoints already live at their slot indices in `from`/`to`).
            self.active[i].end = ov_start;
            self.active.push(PaletteFadeHeader {
                first: ov_end as u16,
                end: f_end,
                start: h.start,
                duration: h.duration,
                curve: h.curve,
            });
            i += 1;
        }
        #[cfg(debug_assertions)]
        self.assert_disjoint();
    }

    /// Start or C0-retarget a palette-range cross-fade from the painter's
    /// live palette mirror to `to`. Returns `true` when an active fade remains
    /// queued, or `false` when the mirror already equals `to`.
    fn start_or_retarget(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
        paint: &Painter,
    ) -> bool {
        let req_start = u32::from(first);
        let req_end = req_start + to.len() as u32;
        let range = req_start as usize..req_end as usize;
        self.ensure_slots(req_end as usize);

        // Capture `from` straight from the live palette mirror (which always
        // holds what was last staged/drawn, giving exact C0 continuity on both
        // exact and partial retargets).
        paint.copy_palette_into(first, &mut self.from[range.clone()]);
        self.to[range.clone()].copy_from_slice(to);

        // Remove or trim any overlapping active fades (pure header edits).
        self.remove_or_trim_overlap(req_start, req_end);

        if self.from[range.clone()] == self.to[range] {
            return false;
        }

        self.active.push(PaletteFadeHeader {
            first,
            end: req_end,
            start: None,
            duration,
            curve,
        });
        #[cfg(debug_assertions)]
        self.assert_disjoint();
        true
    }

    /// Snap all active fades immediately to their exact `to` entries in `paint`
    /// and retire them.
    fn snap_all(&mut self, paint: &mut Painter) {
        while let Some(h) = self.active.pop() {
            let range = usize::from(h.first)..h.end as usize;
            let _ = paint.set_palette(h.first, &self.to[range]);
        }
    }

    fn step(&mut self, sample_time: Option<Instant>, paint: &mut Painter) {
        let Some(t) = sample_time else {
            self.snap_all(paint);
            return;
        };
        let mut i = 0;
        while i < self.active.len() {
            let h = &mut self.active[i];
            if h.duration.is_zero() {
                let done = self.active.swap_remove(i);
                let range = usize::from(done.first)..done.end as usize;
                let _ = paint.set_palette(done.first, &self.to[range]);
                continue;
            }
            let start = *h
                .start
                .get_or_insert_with(|| t.checked_sub(FIRST_FRAME_LEAD).unwrap_or(t));
            let Some(elapsed) = t.checked_duration_since(start) else {
                // Before start: mirror already holds `from`, write nothing.
                i += 1;
                continue;
            };
            if elapsed >= h.duration {
                let done = self.active.swap_remove(i);
                let range = usize::from(done.first)..done.end as usize;
                let _ = paint.set_palette(done.first, &self.to[range]);
                continue;
            }
            if elapsed.is_zero() {
                // Mirror already holds `from`, avoid redundant re-publish.
                i += 1;
                continue;
            }
            let frac = (elapsed.as_secs_f64() / h.duration.as_secs_f64()) as f32;
            let e = h.curve.sample(frac);
            let range = usize::from(h.first)..h.end as usize;
            paint.lerp_palette(h.first, &self.from[range.clone()], &self.to[range], e);
            i += 1;
        }
    }
}

/// Fold `t` into a counted minimum: an earlier time resets the ties to 1, an
/// equal one adds a tie (review S1).
fn fold_min(min: &mut Option<Instant>, ties: &mut u32, t: Instant) {
    match *min {
        Some(cur) if cur < t => {}
        Some(cur) if cur == t => *ties += 1,
        _ => {
            *min = Some(t);
            *ties = 1;
        }
    }
}

/// Take a holder of `t` out of a counted minimum: whether that was the last
/// holder, leaving `min` stale (a lower bound) until the next rebuild.
fn unfold_min(min: Option<Instant>, ties: &mut u32, t: Instant) -> bool {
    if min != Some(t) {
        return false;
    }
    *ties -= 1;
    *ties == 0
}

/// Per-window animation table owned by [`crate::phase::Tree`].
///
/// Capacity is pre-reserved from `Config::nodes` and grows only at registration
/// past the high-water mark — never on steady animating frames.
#[derive(Debug)]
pub(crate) struct AnimTable {
    entries: Vec<AnimEntry>,
    /// Per-node intrusive doubly-linked list head (`NONE_LINK` when empty).
    node_heads: Vec<u32>,
    ambient_count: usize,
    /// Number of non-culled ambient entries currently in view.
    visible_ambient_count: usize,
    /// Number of non-culled ambient entries that have not yet written their
    /// paused rest state (`O(1)` check, N8).
    unwritten_paused_rest_count: usize,
    /// Ambient entries, culled ones included, that wrote their paused rest
    /// (a count, not a flag, so a removal never rebuilds: review S1).
    paused_rest_written_count: usize,
    /// Number of live `Activity::Essential` one-shots, staged ones included
    /// (`O(1)` class check, N8).
    essential_oneshot_count: usize,
    /// Number of staged one-shots not stamped yet (review N3): each is due on
    /// the next frame.
    pending_count: usize,
    /// One-shots, staged ones included, whose node is hidden (F-622): `0`
    /// keeps the demand reads on their O(1) caches.
    hidden_oneshot_count: usize,
    /// A one-shot or band play on a node with no layout waits for the
    /// hidden check after the next frame's layout (F-622).
    hidden_dirty: bool,
    /// The hidden checks run ([`Self::update_hidden`]), for the tests of
    /// what runs one (F-621).
    #[cfg(test)]
    pub(crate) hidden_checks: u32,
    /// Staged one-shots' records in staging order (review N3), stamped and
    /// cleared by the next frame's `prepare_props`. Pre-reserved like
    /// `entries`, so a steady frame never grows it.
    staged: Vec<Staged>,
    /// Set when a removal took the last holder of a `min` with it. A stale
    /// `min` is a lower bound, so a read of it can at worst wake early; the
    /// next frame's [`Self::prepare_props`] rebuilds it first (review S1).
    caches_stale: bool,
    /// Earliest `start` instant across live one-shots (`None` when none live;
    /// lets delayed one-shots return `start` instead of `now`, N4).
    min_oneshot_start: Option<Instant>,
    /// Live one-shots whose start is `min_oneshot_start`: every shot stamped
    /// in one frame ties, so only the last one's removal makes it stale.
    min_oneshot_ties: u32,
    /// OS-imposed motion cap (e.g. Reduce Motion -> `Off`); never overridden by
    /// app `set_motion_mode`.
    os_cap: MotionMode,
    /// App-requested motion mode.
    app_mode: MotionMode,
    /// Effective motion mode = `os_cap.stricter(app_mode)`.
    effective_mode: MotionMode,
    /// Window occluded (minimized, hidden, another Space, or fully covered).
    occluded: bool,
    /// How many times `occluded` changed, wrapping: each cover and each
    /// show adds one ([`crate::phase::Phases::covered_epoch`]).
    covered_epoch: u32,
    /// True after an unsampled [`crate::phase::Phases::frame`] hid loops so
    /// untimed hosts never wedge `wants_frame() == true` (N2b).
    unsampled_hidden: bool,
    /// Optional opt-in ambient idle timeout (`None` by default).
    ambient_idle_timeout: Option<Duration>,
    last_user_input: Option<Instant>,
    /// Earliest stored wake deadline across all visible active looping entries.
    next_loop_due: Option<Instant>,
    /// Visible loops whose due time is `next_loop_due`.
    next_loop_due_ties: u32,
    /// Visible looping entries that still owe their initial draw.
    needs_initial_count: usize,
    /// Whether looping animations are admitted during the currently running
    /// `Props` pass.
    ambient_active_this_frame: bool,
    /// Planned sample time of the currently running sampled frame, if any.
    current_sample_time: Option<Instant>,
    /// Most recent planned sample time passed to [`crate::phase::Phases::frame_sampled`].
    last_sample_time: Option<Instant>,
    /// Cold lazily-allocated table of active palette-range cross-fades.
    palette_fades: Option<Box<PaletteFades>>,
    /// Whether `palette_fades` holds an active fade: kept inline so a frame
    /// with no fade reads one byte, never the Box (`WT2` train fix: the Box
    /// deref on every animated frame cost `release_ease_1k` +31 instructions).
    /// Every path that edits `palette_fades.active` updates it.
    palette_active: bool,
    /// Origin instant for deriving `delta.target.host_ns` when a `frame_sampled`
    /// caller left `delta.target.host_ns == 0` (N2a).
    sampled_clock_origin: Option<Instant>,
    /// Set whenever viewport/layout/registrations change so loop visibility is
    /// re-checked once before scheduling (N6).
    vis_dirty: bool,
    /// Last `Tree::offset_epoch` observed by visibility sync.
    last_vis_offset_epoch: u64,
    /// The table's creation: the placeholder start of a shot an unsampled
    /// frame lands at its end, so that frame reads no clock (review F2/F3).
    epoch: Instant,
    /// Whether the first sampled frame supplied `delta.target.host_ns`, and
    /// the last supplied value: debug builds check every sampled frame
    /// keeps that mode and a supplied clock never goes back (review N2).
    #[cfg(debug_assertions)]
    host_ns_supplied: Option<bool>,
    #[cfg(debug_assertions)]
    last_host_ns: u64,
    /// Cache rebuilds, counted for the S1 tests.
    #[cfg(test)]
    rebuilds: u32,
}

impl AnimTable {
    const INITIAL_CAP: usize = 64;

    pub(crate) fn new(nodes: usize) -> Self {
        Self {
            entries: Vec::with_capacity(nodes.clamp(Self::INITIAL_CAP, 256)),
            staged: Vec::with_capacity(nodes.clamp(Self::INITIAL_CAP, 256)),
            pending_count: 0,
            hidden_oneshot_count: 0,
            hidden_dirty: false,
            #[cfg(test)]
            hidden_checks: 0,
            caches_stale: false,
            node_heads: vec![NONE_LINK; nodes],
            ambient_count: 0,
            visible_ambient_count: 0,
            unwritten_paused_rest_count: 0,
            paused_rest_written_count: 0,
            essential_oneshot_count: 0,
            min_oneshot_start: None,
            min_oneshot_ties: 0,
            os_cap: MotionMode::Full,
            app_mode: MotionMode::Full,
            effective_mode: MotionMode::Full,
            occluded: false,
            covered_epoch: 0,
            unsampled_hidden: false,
            ambient_idle_timeout: None,
            last_user_input: None,
            next_loop_due: None,
            next_loop_due_ties: 0,
            needs_initial_count: 0,
            ambient_active_this_frame: false,
            current_sample_time: None,
            last_sample_time: None,
            palette_fades: None,
            palette_active: false,
            sampled_clock_origin: None,
            vis_dirty: false,
            last_vis_offset_epoch: 0,
            epoch: Instant::now(),
            #[cfg(debug_assertions)]
            host_ns_supplied: None,
            #[cfg(debug_assertions)]
            last_host_ns: 0,
            #[cfg(test)]
            rebuilds: 0,
        }
    }

    pub(crate) const fn current_sample_time(&self) -> Option<Instant> {
        self.current_sample_time
    }

    pub(crate) const fn set_current_sample_time(&mut self, t: Option<Instant>) {
        self.current_sample_time = t;
    }

    pub(crate) const fn last_sample_time(&self) -> Option<Instant> {
        self.last_sample_time
    }

    pub(crate) const fn set_last_sample_time(&mut self, t: Instant) {
        self.last_sample_time = Some(t);
    }

    /// Derive `delta.target.host_ns` from `sample_time` when the host left it
    /// 0 (N2a), so the S-anim and overlay-band clocks agree. Only the band and
    /// its renderer read it, so only a frame with a band derives it, or the
    /// band's publish (review P1).
    pub(crate) fn derive_host_ns(
        &mut self,
        sample_time: Instant,
        delta: &mut kui_records::FrameDelta,
    ) {
        if delta.target.host_ns == 0 {
            let origin = *self.sampled_clock_origin.get_or_insert(sample_time);
            let elapsed_ns = sample_time.saturating_duration_since(origin).as_nanos();
            let clamped = u64::try_from(elapsed_ns).unwrap_or(u64::MAX - 1);
            delta.target.host_ns = 1u64.saturating_add(clamped);
        }
    }

    /// Review N2 residual: a host that supplies `host_ns` on some sampled
    /// frames and leaves it 0 on others mixes its clock with the derived one,
    /// and stamped band one-shots then never reach their end. Until AC1 makes
    /// the frame time one required input, a debug build stops when a sampled
    /// frame changes the mode the first one set, or when a supplied time goes
    /// back (a derived one follows `sample_time`, which a test may move back
    /// on purpose).
    #[cfg(debug_assertions)]
    pub(crate) fn check_host_ns(&mut self, host_ns: u64) {
        let supplied = host_ns != 0;
        let mode = *self.host_ns_supplied.get_or_insert(supplied);
        assert!(
            mode == supplied,
            "frame_sampled: a host must supply delta.target.host_ns on every sampled \
             frame or on none (the first {}, this one {})",
            if mode { "supplied it" } else { "left it 0" },
            if supplied { "supplied it" } else { "left it 0" },
        );
        assert!(
            host_ns >= self.last_host_ns,
            "frame_sampled: delta.target.host_ns went back ({host_ns} after {})",
            self.last_host_ns
        );
        self.last_host_ns = host_ns;
    }

    pub(crate) const fn mark_vis_dirty(&mut self) {
        self.vis_dirty = true;
    }

    pub(crate) const fn needs_vis_sync(&self, offset_epoch: u64) -> bool {
        self.vis_dirty || offset_epoch != self.last_vis_offset_epoch
    }

    pub(crate) const fn mark_vis_synced(&mut self, offset_epoch: u64) {
        self.vis_dirty = false;
        self.last_vis_offset_epoch = offset_epoch;
    }

    #[inline]
    pub(crate) const fn last_vis_offset_epoch(&self) -> u64 {
        self.last_vis_offset_epoch
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.entries.is_empty() && !self.palette_active
    }

    pub(crate) const fn has_ambient(&self) -> bool {
        self.ambient_count > 0
    }

    #[inline]
    pub(crate) const fn ambient_count(&self) -> usize {
        self.ambient_count
    }

    pub(crate) const fn has_oneshots(&self) -> bool {
        self.entries.len() > self.ambient_count
    }

    /// Whether at least one one-shot is live on a non-hidden node (F-627).
    #[inline]
    pub(crate) const fn has_shown_oneshots(&self) -> bool {
        self.entries.len() > self.ambient_count + self.hidden_oneshot_count
    }

    #[inline]
    pub(crate) const fn has_palette_fades(&self) -> bool {
        self.palette_active
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len() + self.palette_fades.as_deref().map_or(0, |p| p.active.len())
    }

    /// Start or C0-retarget a palette-range cross-fade (`Activity::Decorative`)
    /// from `paint`'s live palette mirror to `to`. Returns `true` when an
    /// active fade remains queued, or `false` when the mirror already equals
    /// `to`.
    #[cold]
    #[inline(never)]
    pub(crate) fn fade_palette(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
        paint: &Painter,
    ) -> bool {
        let fades = self
            .palette_fades
            .get_or_insert_with(|| Box::new(PaletteFades::new()));
        let queued = fades.start_or_retarget(first, to, duration, curve, paint);
        self.palette_active = !fades.active.is_empty();
        queued
    }

    /// Snap all active palette cross-fades immediately to their exact targets
    /// in `paint` and retire them (called when entering [`MotionMode::Off`]).
    #[cold]
    #[inline(never)]
    pub(crate) fn snap_palette_fades(&mut self, paint: &mut Painter) {
        if let Some(fades) = self.palette_fades.as_deref_mut()
            && !fades.active.is_empty()
        {
            fades.snap_all(paint);
        }
        self.palette_active = false;
    }

    /// Cancel or trim any active palette cross-fades overlapping
    /// `[first, first + len)`.
    #[cold]
    #[inline(never)]
    pub(crate) fn cancel_palette_fades(&mut self, first: u16, len: usize) {
        if len == 0 {
            return;
        }
        let Some(fades) = self.palette_fades.as_deref_mut() else {
            return;
        };
        if fades.active.is_empty() {
            return;
        }
        let req_start = u32::from(first);
        let req_end = req_start + len as u32;
        fades.remove_or_trim_overlap(req_start, req_end);
        self.palette_active = !fades.active.is_empty();
    }

    /// Step all active palette cross-fades at `sample_time`, staging the
    /// interpolated (or final exact `to`) ranges into `paint` right before
    /// `paint.publish`. Callers test [`Self::has_palette_fades`] inline first,
    /// so a frame with no fade never makes this call.
    #[cold]
    #[inline(never)]
    pub(crate) fn step_palette_fades(&mut self, sample_time: Option<Instant>, paint: &mut Painter) {
        let Some(fades) = self.palette_fades.as_deref_mut() else {
            self.palette_active = false;
            return;
        };
        if !fades.active.is_empty() {
            fades.step(sample_time, paint);
        }
        self.palette_active = !fades.active.is_empty();
    }

    pub(crate) const fn motion_cap(&self) -> MotionMode {
        self.os_cap
    }

    pub(crate) const fn app_motion_mode(&self) -> MotionMode {
        self.app_mode
    }

    pub(crate) const fn is_occluded(&self) -> bool {
        self.occluded
    }

    pub(crate) const fn covered_epoch(&self) -> u32 {
        self.covered_epoch
    }

    pub(crate) const fn is_unsampled_hidden(&self) -> bool {
        self.unsampled_hidden
    }

    /// Wake loops previously hidden by an unsampled `Phases::frame()` when a
    /// timed `Phases::frame_sampled()` resumes (`N2b`).
    pub(crate) fn resume_from_unsampled(&mut self) {
        if !self.unsampled_hidden {
            return;
        }
        self.unsampled_hidden = false;
        if self.effective_mode == MotionMode::Full {
            for entry in &mut self.entries {
                if let AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    next_due,
                    culled,
                    ..
                } = &mut entry.kind
                {
                    *paused_rest_written = false;
                    *needs_initial = !*culled;
                    *next_due = None;
                }
            }
            self.recompute_caches();
        }
    }

    pub(crate) const fn ambient_idle_timeout(&self) -> Option<Duration> {
        self.ambient_idle_timeout
    }

    pub(crate) const fn last_user_input(&self) -> Option<Instant> {
        self.last_user_input
    }

    /// Whether the animation table needs `lanes_with_anim` on the next frame
    /// (false when empty or when only stamped hidden one-shots or occluded /
    /// culled / already-at-rest loops exist; F-627).
    pub(crate) fn needs_frame_pass(&self) -> bool {
        // An active palette fade steps in `lanes_with_anim` (between `Props`
        // and `finish_props`): without the frame pass it would never reach its
        // end and `wants_frame` would stay true (WT2 port, review S4 item 1).
        // A pending (unstamped) staged one-shot stamps once on the next frame
        // that runs (clearing `pending_count` while skipping `Props` if hidden)
        // so `Props` never sees an unstamped `Pending` entry.
        if self.has_shown_oneshots() || self.pending_count > 0 || self.palette_active {
            return true;
        }
        if self.visible_ambient_count == 0 || self.occluded {
            return false;
        }
        if self.unsampled_hidden {
            return self.unwritten_paused_rest_count > 0;
        }
        if self.effective_mode == MotionMode::Full && !self.is_idle_timed_out(self.last_sample_time)
        {
            return self.needs_initial_count > 0
                || self.next_loop_due.is_some()
                || (self.ambient_idle_timeout.is_some() && self.last_user_input.is_some());
        }
        self.unwritten_paused_rest_count > 0
    }

    /// Rebuild every cache from the entries: O(entries). Registration and
    /// removal keep the caches in O(1) ([`Self::cache_add`],
    /// [`Self::cache_sub`]); this runs where a pass already walks every entry,
    /// or once at the next frame after a removal took the last holder of a
    /// `min` with it (review S1).
    fn recompute_caches(&mut self) {
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
        self.visible_ambient_count = 0;
        self.unwritten_paused_rest_count = 0;
        self.paused_rest_written_count = 0;
        self.essential_oneshot_count = 0;
        self.pending_count = 0;
        self.hidden_oneshot_count = 0;
        self.min_oneshot_start = None;
        self.min_oneshot_ties = 0;
        self.next_loop_due = None;
        self.next_loop_due_ties = 0;
        self.needs_initial_count = 0;
        for i in 0..self.entries.len() {
            let entry = self.entries[i];
            self.hidden_oneshot_count += usize::from(entry.hidden);
            self.cache_add(&entry.kind, entry.activity);
        }
        self.caches_stale = false;
    }

    /// Fold one new entry into the caches. Every cache is monotone under
    /// insert (counts go up, the start and due `min`s fold with their ties),
    /// so a registration is O(1), never a walk (review S1).
    fn cache_add(&mut self, kind: &AnimKind, activity: Activity) {
        match kind {
            AnimKind::OneShot { value } => {
                if activity == Activity::Essential {
                    self.essential_oneshot_count += 1;
                }
                fold_min(
                    &mut self.min_oneshot_start,
                    &mut self.min_oneshot_ties,
                    value.start(),
                );
            }
            AnimKind::Pending { .. } => {
                if activity == Activity::Essential {
                    self.essential_oneshot_count += 1;
                }
                self.pending_count += 1;
            }
            AnimKind::Ambient {
                paused_rest_written,
                needs_initial,
                next_due,
                culled,
                ..
            } => {
                self.paused_rest_written_count += usize::from(*paused_rest_written);
                if !*culled {
                    self.visible_ambient_count += 1;
                    self.unwritten_paused_rest_count += usize::from(!*paused_rest_written);
                    self.needs_initial_count += usize::from(*needs_initial);
                    if let Some(d) = *next_due {
                        fold_min(&mut self.next_loop_due, &mut self.next_loop_due_ties, d);
                    }
                }
            }
        }
    }

    /// Take one removed or replaced entry out of the caches: the counts go
    /// down at once, and a `min` (the earliest one-shot start, the earliest
    /// loop due) loses a tie. The caches go stale only when the last holder
    /// of a `min` leaves (review S1).
    fn cache_sub(&mut self, kind: &AnimKind, activity: Activity) {
        let stale = match kind {
            AnimKind::OneShot { value } => {
                if activity == Activity::Essential {
                    self.essential_oneshot_count -= 1;
                }
                unfold_min(
                    self.min_oneshot_start,
                    &mut self.min_oneshot_ties,
                    value.start(),
                )
            }
            AnimKind::Pending { .. } => {
                if activity == Activity::Essential {
                    self.essential_oneshot_count -= 1;
                }
                self.pending_count -= 1;
                false
            }
            AnimKind::Ambient {
                paused_rest_written,
                needs_initial,
                next_due,
                culled,
                ..
            } => {
                self.paused_rest_written_count -= usize::from(*paused_rest_written);
                if *culled {
                    false
                } else {
                    self.visible_ambient_count -= 1;
                    self.unwritten_paused_rest_count -= usize::from(!*paused_rest_written);
                    self.needs_initial_count -= usize::from(*needs_initial);
                    next_due.is_some_and(|d| {
                        unfold_min(self.next_loop_due, &mut self.next_loop_due_ties, d)
                    })
                }
            }
        };
        self.caches_stale |= stale;
    }

    /// Rebuild the caches if a removal since the last frame took the last
    /// holder of a `min` with it: once, at the top of [`Self::prepare_props`]
    /// (review S1).
    fn refresh_caches(&mut self) {
        if self.caches_stale {
            self.recompute_caches();
        }
        self.debug_assert_invariants();
    }

    /// The quantum depends on the scale, so every running loop re-solves its
    /// next step on the next frame (review S2).
    pub(crate) fn on_scale_change(&mut self) {
        if self.ambient_count == 0 || self.effective_mode != MotionMode::Full {
            return;
        }
        for entry in &mut self.entries {
            if let AnimKind::Ambient {
                needs_initial,
                next_due,
                culled,
                paused_rest_written,
                ..
            } = &mut entry.kind
                && !*culled
                && !*paused_rest_written
            {
                *needs_initial = true;
                *next_due = None;
            }
        }
        self.recompute_caches();
    }

    /// Update out-of-view culling for looping entries (Batch 11 point 3 / N6).
    /// Returns `true` if any entry's visibility changed.
    pub(crate) fn update_visibility(&mut self, mut is_visible: impl FnMut(NodeId) -> bool) -> bool {
        if self.ambient_count == 0 {
            return false;
        }
        let mut changed = false;
        for entry in &mut self.entries {
            if let AnimKind::Ambient {
                needs_initial,
                next_due,
                culled,
                paused_rest_written,
                ..
            } = &mut entry.kind
            {
                let next_culled = !is_visible(entry.node);
                if next_culled != *culled {
                    *culled = next_culled;
                    if next_culled {
                        *needs_initial = false;
                        *next_due = None;
                    } else if !*paused_rest_written && self.effective_mode == MotionMode::Full {
                        *needs_initial = true;
                        *next_due = None;
                    }
                    changed = true;
                }
            }
        }
        if changed {
            self.recompute_caches();
            self.debug_assert_invariants();
        }
        changed
    }

    /// Update out-of-view culling for looping entries owned by `node` alone,
    /// walking only `node`'s intrusive channel chain (`O(channels of node)`,
    /// F-631). Returns `true` if any entry's visibility changed; the caller
    /// runs [`Self::finish_visibility_sync`] once after the pass.
    pub(crate) fn retest_node(&mut self, node: NodeId, in_view: bool) -> bool {
        let mut cur = self
            .node_heads
            .get(node.index() as usize)
            .copied()
            .unwrap_or(NONE_LINK);
        let next_culled = !in_view;
        let mut changed = false;
        while cur != NONE_LINK {
            let idx = cur as usize;
            let entry = &mut self.entries[idx];
            cur = entry.next_for_node;
            if entry.node != node {
                continue;
            }
            if let AnimKind::Ambient {
                needs_initial,
                next_due,
                culled,
                paused_rest_written,
                ..
            } = &mut entry.kind
                && next_culled != *culled
            {
                *culled = next_culled;
                if next_culled {
                    *needs_initial = false;
                    *next_due = None;
                } else if !*paused_rest_written && self.effective_mode == MotionMode::Full {
                    *needs_initial = true;
                    *next_due = None;
                }
                changed = true;
            }
        }
        changed
    }

    /// Recompute caches after a scoped visibility pass flipped at least one
    /// looping entry (F-631).
    pub(crate) fn finish_visibility_sync(&mut self) {
        self.recompute_caches();
        self.debug_assert_invariants();
    }

    /// Debug builds: every looping entry's `culled` matches `!is_visible(node)`
    /// (F-631).
    #[cfg(debug_assertions)]
    pub(crate) fn debug_assert_visibility_fresh(&self, mut is_visible: impl FnMut(NodeId) -> bool) {
        for entry in &self.entries {
            if let AnimKind::Ambient { culled, .. } = entry.kind {
                let in_view = is_visible(entry.node);
                debug_assert_eq!(
                    culled, !in_view,
                    "ambient loop on {:?} ch {} has stale visibility after scoped sync",
                    entry.node, entry.channel
                );
            }
        }
    }

    /// Debug builds: invoke `f` once for each live looping entry's node
    /// (F-631).
    #[cfg(debug_assertions)]
    pub(crate) fn for_each_ambient_node(&self, mut f: impl FnMut(NodeId)) {
        for entry in &self.entries {
            if matches!(entry.kind, AnimKind::Ambient { .. }) {
                f(entry.node);
            }
        }
    }

    pub(crate) fn set_ambient_idle_timeout(&mut self, timeout: Option<Duration>) {
        self.ambient_idle_timeout = timeout;
        if timeout.is_none()
            && self.effective_mode == MotionMode::Full
            && self.paused_rest_written_count > 0
        {
            for entry in &mut self.entries {
                if let AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    next_due,
                    culled,
                    ..
                } = &mut entry.kind
                    && *paused_rest_written
                {
                    *paused_rest_written = false;
                    if !*culled {
                        *needs_initial = true;
                    }
                    *next_due = None;
                }
            }
            self.recompute_caches();
        }
    }

    /// Update the app-requested [`MotionMode`]. Returns the new effective mode.
    pub(crate) fn set_motion_mode(&mut self, mode: MotionMode) -> MotionMode {
        self.app_mode = mode;
        self.apply_effective_mode()
    }

    /// Update the OS-imposed [`MotionMode`] cap. Returns the new effective mode.
    pub(crate) fn set_motion_cap(&mut self, cap: MotionMode) -> MotionMode {
        self.os_cap = cap;
        self.apply_effective_mode()
    }

    fn apply_effective_mode(&mut self) -> MotionMode {
        let next = self.os_cap.stricter(self.app_mode);
        if self.effective_mode == next {
            return next;
        }
        self.effective_mode = next;
        for entry in &mut self.entries {
            match &mut entry.kind {
                AnimKind::OneShot { value } => {
                    if next == MotionMode::Off {
                        value.snap();
                    }
                }
                AnimKind::Pending { snap, .. } => {
                    *snap |= next == MotionMode::Off;
                }
                AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    next_due,
                    culled,
                    ..
                } => {
                    if next == MotionMode::Full {
                        *paused_rest_written = false;
                        *needs_initial = !*culled;
                        *next_due = None;
                    } else {
                        *needs_initial = false;
                        *next_due = None;
                    }
                }
            }
        }
        self.recompute_caches();
        next
    }

    /// Update whether the window is occluded (minimized, hidden, another Space,
    /// or fully covered).
    ///
    /// While `occluded == true`, looping animations stop 100% (0 frames, 0
    /// wakes). When `occluded` clears to `false`, active loops resume cleanly
    /// on the first visible frame at the current planned time.
    pub(crate) fn set_occluded(&mut self, occluded: bool) -> bool {
        if self.occluded == occluded {
            return false;
        }
        self.occluded = occluded;
        // Both edges: a deadline armed under a cover sees the show too.
        self.covered_epoch = self.covered_epoch.wrapping_add(1);
        if occluded && self.pending_count > 0 {
            // A covered window draws no start frame: staged one-shots land on
            // their end value at the next frame (review S3).
            for entry in &mut self.entries {
                if let AnimKind::Pending { snap, .. } = &mut entry.kind {
                    *snap = true;
                }
            }
        }
        if !occluded && self.effective_mode == MotionMode::Full {
            for entry in &mut self.entries {
                if let AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    next_due,
                    culled,
                    ..
                } = &mut entry.kind
                    && !*paused_rest_written
                    && !*culled
                {
                    *needs_initial = true;
                    *next_due = None;
                }
            }
            self.recompute_caches();
        }
        true
    }

    /// Record non-synthetic user input at `now`, resetting the opt-in ambient
    /// idle timer and waking any idle-paused ambient animations under
    /// [`MotionMode::Full`].
    ///
    /// Fast no-op when `ambient_idle_timeout` is `None` (default), so pointer
    /// moves never scan entries or disturb running loop schedules (N1/N8).
    /// Returns `true` if any idle-paused loop was woken.
    pub(crate) fn note_user_input(&mut self, now: Instant) -> bool {
        if self.ambient_idle_timeout.is_none() {
            return false;
        }
        self.last_user_input = Some(match self.last_user_input {
            Some(prev) if prev > now => prev,
            _ => now,
        });
        if self.effective_mode != MotionMode::Full || self.paused_rest_written_count == 0 {
            return false;
        }
        let mut woke = false;
        for entry in &mut self.entries {
            if let AnimKind::Ambient {
                paused_rest_written,
                needs_initial,
                next_due,
                culled,
                ..
            } = &mut entry.kind
                && *paused_rest_written
            {
                *paused_rest_written = false;
                if !*culled {
                    *needs_initial = true;
                }
                *next_due = None;
                woke = true;
            }
        }
        if woke {
            self.recompute_caches();
        }
        woke
    }

    fn is_idle_timed_out(&self, at: Option<Instant>) -> bool {
        let (Some(timeout), Some(now), Some(last)) =
            (self.ambient_idle_timeout, at, self.last_user_input)
        else {
            return false;
        };
        now.saturating_duration_since(last) >= timeout
    }

    /// Whether ambient motion is paused at `at` (due to occlusion,
    /// [`MotionMode::Calm`]/[`MotionMode::Off`], or an opt-in idle timeout).
    pub(crate) fn is_ambient_paused(&self, at: Option<Instant>) -> bool {
        self.occluded || self.effective_mode != MotionMode::Full || self.is_idle_timed_out(at)
    }

    /// O(channels of `node`) intrusive chain lookup.
    fn find(&self, node: NodeId, channel: u16) -> Option<usize> {
        let mut cur = self
            .node_heads
            .get(node.index() as usize)
            .copied()
            .unwrap_or(NONE_LINK);
        while cur != NONE_LINK {
            let idx = cur as usize;
            let entry = &self.entries[idx];
            debug_assert_eq!(
                entry.node.index(),
                node.index(),
                "AnimTable chain node mismatch"
            );
            if entry.channel == channel && entry.node == node {
                return Some(idx);
            }
            cur = entry.next_for_node;
        }
        None
    }

    /// Remove entry at `idx` in O(1), unlinking from its node's intrusive chain
    /// and fixing the swapped-in entry's back-pointers.
    fn remove_at(&mut self, idx: usize) -> AnimEntry {
        let target = self.entries[idx];
        let target_nidx = target.node.index() as usize;
        if target.prev_for_node == NONE_LINK {
            self.node_heads[target_nidx] = target.next_for_node;
        } else {
            self.entries[target.prev_for_node as usize].next_for_node = target.next_for_node;
        }
        if target.next_for_node != NONE_LINK {
            self.entries[target.next_for_node as usize].prev_for_node = target.prev_for_node;
        }

        let removed = self.entries.swap_remove(idx);
        if matches!(removed.kind, AnimKind::Ambient { .. }) {
            self.ambient_count -= 1;
        }
        self.hidden_oneshot_count -= usize::from(removed.hidden);
        self.cache_sub(&removed.kind, removed.activity);

        // Fix back-pointers of the entry moved from the tail into `idx`.
        if idx < self.entries.len() {
            let moved_idx = idx as u32;
            let moved = self.entries[idx];
            if moved.prev_for_node == NONE_LINK {
                self.node_heads[moved.node.index() as usize] = moved_idx;
            } else {
                self.entries[moved.prev_for_node as usize].next_for_node = moved_idx;
            }
            if moved.next_for_node != NONE_LINK {
                self.entries[moved.next_for_node as usize].prev_for_node = moved_idx;
            }
        }
        if let AnimKind::Pending { slot, .. } = removed.kind {
            self.drop_staged(slot);
        }
        removed
    }

    /// A staged one-shot left before its frame: pop its record when it is
    /// the newest, and compact the records once orphans outnumber the live
    /// ones, so a covered window's cancel-and-retarget never piles them up
    /// (review F4/F5). Call with the chains consistent.
    fn drop_staged(&mut self, slot: u32) {
        if slot as usize + 1 == self.staged.len() {
            self.staged.pop();
        } else if self.staged.len() > 2 * self.pending_count + 64 {
            let mut kept = 0;
            for i in 0..self.staged.len() {
                let rec = self.staged[i];
                if let Some(idx) = self.find(rec.node, rec.channel)
                    && let AnimKind::Pending { slot, .. } = &mut self.entries[idx].kind
                    && *slot as usize == i
                {
                    *slot = u32::try_from(kept).expect("staged one-shots fit in u32");
                    self.staged[kept] = rec;
                    kept += 1;
                }
            }
            self.staged.truncate(kept);
        }
    }

    /// Insert or replace `(node, channel)`. O(channels of `node`): the caches
    /// update in O(1); a replace that took the last holder of a `min` leaves
    /// them stale for the next frame's one rebuild (review S1). Returns the
    /// change in ambient loop count on `node` (`-1`, `0`, or `+1`; F-631).
    fn upsert(&mut self, node: NodeId, channel: u16, activity: Activity, kind: AnimKind) -> i8 {
        let is_ambient = matches!(kind, AnimKind::Ambient { .. });
        if let Some(idx) = self.find(node, channel) {
            let old = self.entries[idx];
            self.cache_sub(&old.kind, old.activity);
            let was_ambient = matches!(old.kind, AnimKind::Ambient { .. });
            // A new motion starts shown: its lease hides it again (F-622).
            self.hidden_oneshot_count -= usize::from(old.hidden);
            self.entries[idx].hidden = false;
            self.entries[idx].activity = activity;
            self.entries[idx].kind = kind;
            if was_ambient && !is_ambient {
                self.ambient_count -= 1;
            } else if !was_ambient && is_ambient {
                self.ambient_count += 1;
            }
            if is_ambient {
                self.vis_dirty = true;
            }
            self.cache_add(&kind, activity);
            if let AnimKind::Pending { slot, .. } = old.kind
                && !matches!(kind, AnimKind::Pending { .. })
            {
                self.drop_staged(slot);
            }
            self.debug_assert_invariants();
            return i8::from(is_ambient) - i8::from(was_ambient);
        }

        let nidx = node.index() as usize;
        if nidx >= self.node_heads.len() {
            self.node_heads.resize(nidx + 1, NONE_LINK);
        }
        let idx = u32::try_from(self.entries.len()).expect("AnimTable entry count fits in u32");
        let old_head = self.node_heads[nidx];
        self.entries.push(AnimEntry {
            node,
            channel,
            activity,
            prev_for_node: NONE_LINK,
            next_for_node: old_head,
            hidden: false,
            kind,
        });
        if old_head != NONE_LINK {
            self.entries[old_head as usize].prev_for_node = idx;
        }
        self.node_heads[nidx] = idx;
        if is_ambient {
            self.ambient_count += 1;
            self.vis_dirty = true;
        }
        self.cache_add(&kind, activity);
        self.debug_assert_invariants();
        i8::from(is_ambient)
    }

    fn debug_assert_invariants(&self) {
        #[cfg(debug_assertions)]
        {
            let mut ambient = 0usize;
            let mut visible_ambient = 0usize;
            let mut unwritten_paused = 0usize;
            let mut essential_oneshots = 0usize;
            let mut pending = 0usize;
            let mut hidden = 0usize;
            let (mut min_start, mut min_ties) = (None, 0);
            let (mut loop_due, mut due_ties) = (None, 0);
            let mut paused = 0usize;
            let mut initial = 0usize;
            for (i, e) in self.entries.iter().enumerate() {
                let idx = i as u32;
                let nidx = e.node.index() as usize;
                debug_assert!(nidx < self.node_heads.len());
                if e.prev_for_node == NONE_LINK {
                    debug_assert_eq!(self.node_heads[nidx], idx, "head pointer drift");
                } else {
                    debug_assert_eq!(
                        self.entries[e.prev_for_node as usize].next_for_node, idx,
                        "prev->next back-pointer drift"
                    );
                }
                if e.next_for_node != NONE_LINK {
                    debug_assert_eq!(
                        self.entries[e.next_for_node as usize].prev_for_node, idx,
                        "next->prev back-pointer drift"
                    );
                }
                hidden += usize::from(e.hidden);
                debug_assert!(
                    !e.hidden || !matches!(e.kind, AnimKind::Ambient { .. }),
                    "a loop is never hidden, only culled"
                );
                match e.kind {
                    AnimKind::OneShot { value } => {
                        if e.activity == Activity::Essential {
                            essential_oneshots += 1;
                        }
                        fold_min(&mut min_start, &mut min_ties, value.start());
                    }
                    AnimKind::Pending { slot, .. } => {
                        if e.activity == Activity::Essential {
                            essential_oneshots += 1;
                        }
                        pending += 1;
                        debug_assert!(
                            (slot as usize) < self.staged.len()
                                || self.current_sample_time.is_none(),
                            "a staged one-shot lost its record"
                        );
                    }
                    AnimKind::Ambient {
                        culled,
                        paused_rest_written,
                        needs_initial,
                        next_due,
                        ..
                    } => {
                        ambient += 1;
                        paused += usize::from(paused_rest_written);
                        if !culled {
                            visible_ambient += 1;
                            unwritten_paused += usize::from(!paused_rest_written);
                            initial += usize::from(needs_initial);
                            if let Some(d) = next_due {
                                fold_min(&mut loop_due, &mut due_ties, d);
                            }
                        }
                    }
                }
            }
            debug_assert_eq!(self.pending_count, pending, "pending_count drifted");
            debug_assert_eq!(
                self.hidden_oneshot_count, hidden,
                "hidden_oneshot_count drifted"
            );
            debug_assert_eq!(
                self.paused_rest_written_count, paused,
                "paused count drifted"
            );
            debug_assert_eq!(self.needs_initial_count, initial, "initial count drifted");
            // A removal that took the last holder of a `min` leaves the `min`s
            // stale until the next frame's rebuild; the counts are exact.
            if !self.caches_stale {
                debug_assert_eq!(
                    (self.min_oneshot_start, self.min_oneshot_ties),
                    (min_start, min_ties),
                    "min_oneshot_start drifted"
                );
                debug_assert_eq!(
                    (self.next_loop_due, self.next_loop_due_ties),
                    (loop_due, due_ties),
                    "next_loop_due drifted"
                );
            }
            debug_assert_eq!(self.ambient_count, ambient, "ambient_count drifted");
            debug_assert_eq!(
                self.visible_ambient_count, visible_ambient,
                "visible_ambient_count drifted"
            );
            debug_assert_eq!(
                self.unwritten_paused_rest_count, unwritten_paused,
                "unwritten_paused_rest_count drifted"
            );
            debug_assert_eq!(
                self.essential_oneshot_count, essential_oneshots,
                "essential_oneshot_count drifted"
            );
        }
    }

    /// Register a timed one-shot [`Track`] on `(node, channel)`.
    ///
    /// Under [`MotionMode::Off`] the track is immediately snapped to its exact
    /// end value so one `Props` pass writes the final value and settles.
    pub(crate) fn register_track(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        mut track: Track,
    ) -> i8 {
        if self.effective_mode == MotionMode::Off {
            track.snap();
        }
        self.upsert(
            node,
            channel,
            activity,
            AnimKind::OneShot {
                value: AnimValue::Track(track),
            },
        )
    }

    /// Stage a timed one-shot on `(node, channel)` toward `to` with no start
    /// time (review N3): the next sampled frame stamps it with that frame's
    /// sample time, so it starts at the frame, never at the caller's time. A
    /// live one-shot on the channel seeds it (C0: `from` is that motion
    /// sampled at the stamping time); otherwise it starts from
    /// `fallback_from`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the staged form of `Lease::retarget_track`'s arguments"
    )]
    pub(crate) fn stage_track(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        fallback_from: f32,
        to: f32,
        duration: Duration,
        curve: Curve,
    ) -> i8 {
        self.stage(
            node,
            channel,
            activity,
            (fallback_from, 0.0),
            |(from, _)| PendingShot::Track {
                from,
                to,
                duration,
                curve,
            },
        )
    }

    /// Stage a [`Spring`] on `(node, channel)` toward `to` with no start time
    /// (review N3), seeded by the live one-shot's position and velocity at the
    /// stamping frame (C1), or by `(fallback_pos, 0)`.
    pub(crate) fn stage_spring(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        fallback_pos: f32,
        to: f32,
        config: SpringConfig,
    ) -> i8 {
        self.stage(
            node,
            channel,
            activity,
            (fallback_pos, 0.0),
            |(pos, vel)| PendingShot::Spring {
                pos,
                vel,
                to,
                config,
            },
        )
    }

    /// The staging both forms share. A live stamped one-shot moves into the
    /// new record as the seed; a staged one keeps its record (and so its
    /// seed), and the new shot starts where the staged one would have.
    fn stage(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        fallback: (f32, f32),
        make_shot: impl FnOnce((f32, f32)) -> PendingShot,
    ) -> i8 {
        let snap = self.effective_mode == MotionMode::Off || self.occluded;
        if self.pending_count == 0 {
            // Every record left is an orphan (review F4).
            self.staged.clear();
        }
        let live = self.find(node, channel).map(|idx| self.entries[idx].kind);
        let (start, slot) = match live {
            Some(AnimKind::Pending {
                shot: staged, slot, ..
            }) => (staged.at_start(), slot),
            Some(AnimKind::OneShot { value }) => {
                (fallback, self.push_staged(node, channel, Some(value)))
            }
            Some(AnimKind::Ambient { .. }) | None => {
                (fallback, self.push_staged(node, channel, None))
            }
        };
        self.upsert(
            node,
            channel,
            activity,
            AnimKind::Pending {
                shot: make_shot(start),
                slot,
                snap,
            },
        )
    }

    fn push_staged(&mut self, node: NodeId, channel: u16, seed: Option<AnimValue>) -> u32 {
        let slot = u32::try_from(self.staged.len()).expect("staged one-shots fit in u32");
        self.staged.push(Staged {
            node,
            channel,
            seed,
        });
        slot
    }

    /// Stamp every staged one-shot to start [`FIRST_FRAME_LEAD`] before the
    /// frame's sample time `t` (review N3, `w-design` ruling 9), so the frame
    /// shows its first step. A retarget of a running motion is seeded by that
    /// motion sampled at the same start, so the value stays continuous. With
    /// no sample time (an unsampled [`crate::phase::Phases::frame`]) each
    /// lands snapped at its end: that frame writes every one-shot's end value
    /// and retires it, so the start it is given is never read.
    ///
    /// After it no entry is [`AnimKind::Pending`], so the per-frame reads in
    /// `Props` and [`Self::finish_props`] match only stamped one-shots.
    #[cold]
    #[inline(never)]
    fn stamp_staged(&mut self, sample_time: Option<Instant>, scale: f32) {
        // An unsampled frame's shots snap, so their start is a placeholder:
        // the last sampled time, or the table's creation (no clock read).
        let t = sample_time.or(self.last_sample_time).unwrap_or(self.epoch);
        let start = t.checked_sub(FIRST_FRAME_LEAD).unwrap_or(t);
        for i in 0..self.staged.len() {
            let rec = self.staged[i];
            let Some(idx) = self.find(rec.node, rec.channel) else {
                continue;
            };
            let AnimKind::Pending { shot, slot, snap } = self.entries[idx].kind else {
                continue;
            };
            if slot as usize != i {
                continue;
            }
            let should_snap =
                snap || sample_time.is_none() || self.effective_mode == MotionMode::Off;
            let seed = match (sample_time, should_snap) {
                (Some(_), false) => rec.seed.map(|seed| seed.sample(start, scale)),
                _ => None,
            };
            let mut value = shot.stamp(start, seed);
            if should_snap {
                value.snap();
            }
            self.entries[idx].kind = AnimKind::OneShot { value };
            self.pending_count -= 1;
            fold_min(
                &mut self.min_oneshot_start,
                &mut self.min_oneshot_ties,
                start,
            );
        }
        self.staged.clear();
        debug_assert_eq!(self.pending_count, 0, "every staged one-shot has a record");
    }

    /// Register an analytical [`Spring`] on `(node, channel)`.
    pub(crate) fn register_spring(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        mut spring: Spring,
    ) -> i8 {
        if self.effective_mode == MotionMode::Off {
            spring.snap();
        }
        self.upsert(
            node,
            channel,
            activity,
            AnimKind::OneShot {
                value: AnimValue::Spring(spring),
            },
        )
    }

    /// Register a looping [`Activity::Ambient`] animation on `(node, channel)`
    /// anchored at `phase_origin`, optionally carrying a closed-form
    /// [`LoopSpec`] for perceptual-step vsync wake pacing.
    ///
    /// Does not seed the opt-in idle timer from `phase_origin` (which may be a
    /// shared epoch older than the timeout); seeds only from real user activity
    /// or the first sampled frame.
    pub(crate) fn register_ambient(
        &mut self,
        node: NodeId,
        channel: u16,
        phase_origin: Instant,
        spec: Option<LoopSpec>,
        last_user_activity: Option<Instant>,
    ) -> i8 {
        if let Some(activity) = last_user_activity {
            self.last_user_input = Some(match self.last_user_input {
                Some(prev) if prev > activity => prev,
                _ => activity,
            });
        }
        self.upsert(
            node,
            channel,
            Activity::Ambient,
            AnimKind::Ambient {
                phase_origin,
                spec,
                paused_rest_written: false,
                needs_initial: true,
                next_due: None,
                culled: false,
            },
        )
    }

    /// Cancel a single `(node, channel)` registration in O(channels of `node`),
    /// returning `Some(was_ambient)` if one was removed (F-631).
    pub(crate) fn cancel_tracked(&mut self, node: NodeId, channel: u16) -> Option<bool> {
        let idx = self.find(node, channel)?;
        let removed = self.remove_at(idx);
        self.debug_assert_invariants();
        Some(matches!(removed.kind, AnimKind::Ambient { .. }))
    }

    /// Cancel a single `(node, channel)` registration in O(channels of `node`)
    /// (a `min` it held is rebuilt at the next frame: review S1).
    ///
    /// Note: cancelling removes the registration without marking `Props`; the
    /// last written value stays on screen until the caller updates it.
    #[cfg(test)]
    pub(crate) fn cancel(&mut self, node: NodeId, channel: u16) -> bool {
        self.cancel_tracked(node, channel).is_some()
    }

    /// Drop every one-shot and looping registration owned by `node` in
    /// O(channels of `node`), returning `(removed_total, removed_ambient)`
    /// (F-631).
    pub(crate) fn unmount_tracked(&mut self, node: NodeId) -> (usize, usize) {
        let nidx = node.index() as usize;
        if nidx >= self.node_heads.len() || self.node_heads[nidx] == NONE_LINK {
            return (0, 0);
        }
        // A stale id whose slot a live node took again owns none of that
        // node's entries (F-642).
        if self.entries[self.node_heads[nidx] as usize].node != node {
            return (0, 0);
        }
        let mut removed = 0;
        let mut removed_ambient = 0;
        while self.node_heads[nidx] != NONE_LINK {
            let head = self.node_heads[nidx] as usize;
            debug_assert_eq!(self.entries[head].node, node);
            let entry = self.remove_at(head);
            removed_ambient += usize::from(matches!(entry.kind, AnimKind::Ambient { .. }));
            removed += 1;
        }
        (removed, removed_ambient)
    }

    /// Drop every one-shot and looping registration owned by `node` in
    /// O(channels of `node`), one load when `node` has none (a `min` they
    /// held is rebuilt at the next frame: review S1).
    #[cfg(test)]
    pub(crate) fn unmount(&mut self, node: NodeId) -> usize {
        self.unmount_tracked(node).0
    }

    /// Whether a one-shot is due at `at`: a staged one always (it starts at
    /// the next frame), a stamped one once its start has come. A hidden
    /// one is never due (F-622).
    fn has_due_oneshot(&self, at: Option<Instant>) -> bool {
        if !self.has_shown_oneshots() {
            return false;
        }
        if self.hidden_oneshot_count > 0 {
            return self.shown_oneshot_due(at);
        }
        self.pending_count > 0 || self.stamped_oneshot_due(at)
    }

    /// [`Self::has_due_oneshot`] while both hidden and shown one-shots exist
    /// (F-622, F-627): the caches count hidden ones too, so this walks the
    /// entries. Hidden one-shots stay dormant with zero `Props` work until
    /// their node is shown.
    #[cold]
    #[inline(never)]
    fn shown_oneshot_due(&self, at: Option<Instant>) -> bool {
        self.entries.iter().any(|e| {
            !e.hidden
                && match e.kind {
                    AnimKind::OneShot { value } => at.is_none_or(|t| value.start() <= t),
                    AnimKind::Pending { .. } => true,
                    AnimKind::Ambient { .. } => false,
                }
        })
    }

    /// The earliest start of a shown one-shot, `now` for a staged one, or
    /// `None` when every one-shot is hidden (F-622; the walk of
    /// [`Self::shown_oneshot_due`]).
    #[cold]
    #[inline(never)]
    fn shown_oneshot_deadline(&self, now: Instant) -> Option<Instant> {
        let mut dl: Option<Instant> = None;
        for e in &self.entries {
            let at = match e.kind {
                _ if e.hidden => continue,
                AnimKind::OneShot { value } => value.start().max(now),
                AnimKind::Pending { .. } => return Some(now),
                AnimKind::Ambient { .. } => continue,
            };
            dl = Some(dl.map_or(at, |cur| cur.min(at)));
        }
        dl
    }

    /// Hide or show each one-shot by `is_hidden(node)` (F-622, F-627): a node a
    /// parent's Measure stopped measuring, so it is drawn nowhere. A hidden
    /// one-shot asks for no frame and skips `Props` sampling and retirement
    /// while hidden, and a staged one snaps to its end value, as under a cover
    /// (review S3), so it never plays late. On show it samples once at that
    /// frame's time (continuing mid-flight, never from its start, or landing
    /// on its end value and retiring if it already ended or snapped). Returns
    /// whether any one-shot changed.
    pub(crate) fn update_hidden(&mut self, mut is_hidden: impl FnMut(NodeId) -> bool) -> bool {
        self.hidden_dirty = false;
        #[cfg(test)]
        {
            self.hidden_checks += 1;
        }
        if !self.has_oneshots() {
            return false;
        }
        let (mut hid, mut shown) = (0, 0);
        for e in &mut self.entries {
            let snap = match &mut e.kind {
                AnimKind::Ambient { .. } => continue,
                AnimKind::OneShot { .. } => None,
                AnimKind::Pending { snap, .. } => Some(snap),
            };
            let hidden = is_hidden(e.node);
            if hidden && let Some(snap) = snap {
                *snap = true;
            }
            if hidden != e.hidden {
                e.hidden = hidden;
                hid += usize::from(hidden);
                shown += usize::from(!hidden);
            }
        }
        self.hidden_oneshot_count = self.hidden_oneshot_count + hid - shown;
        self.debug_assert_invariants();
        hid + shown > 0
    }

    /// Whether a one-shot is hidden (F-622): only then can a show change one
    /// (F-621).
    pub(crate) const fn has_hidden_oneshots(&self) -> bool {
        self.hidden_oneshot_count > 0
    }

    /// Whether [`Self::update_hidden`] would change nothing: each
    /// one-shot's hidden state is `is_hidden(node)`'s, and a hidden staged
    /// one snaps (F-621, debug builds).
    #[cfg(debug_assertions)]
    pub(crate) fn hidden_is_fresh(&self, mut is_hidden: impl FnMut(NodeId) -> bool) -> bool {
        self.entries.iter().all(|e| {
            let snap = match e.kind {
                AnimKind::Ambient { .. } => return true,
                AnimKind::OneShot { .. } => true,
                AnimKind::Pending { snap, .. } => snap,
            };
            let hidden = is_hidden(e.node);
            hidden == e.hidden && (snap || !hidden)
        })
    }

    /// The one-shot just registered on `(node, channel)` starts hidden
    /// (F-622): its node has no layout and no frame is owed that could show
    /// it, so a staged shot snaps at once and never plays late. Shown, it
    /// is re-checked by the resize that shows it.
    #[cold]
    #[inline(never)]
    pub(crate) fn hide_new(&mut self, node: NodeId, channel: u16) {
        let Some(idx) = self.find(node, channel) else {
            return;
        };
        let e = &mut self.entries[idx];
        match &mut e.kind {
            AnimKind::Ambient { .. } => return,
            AnimKind::OneShot { .. } => {}
            AnimKind::Pending { snap, .. } => *snap = true,
        }
        if !e.hidden {
            e.hidden = true;
            self.hidden_oneshot_count += 1;
        }
        self.debug_assert_invariants();
    }

    /// A one-shot was registered on a node with no layout while a frame is
    /// owed (F-622): that frame's layout may show it (a pane shown in the
    /// same turn), so the hidden check after it decides.
    pub(crate) const fn mark_hidden_dirty(&mut self) {
        self.hidden_dirty = true;
    }

    /// Whether a registration waits for the hidden check after layout.
    pub(crate) const fn hidden_dirty(&self) -> bool {
        self.hidden_dirty
    }

    /// Whether a stamped one-shot is due at `at` (an unsampled frame: all).
    fn stamped_oneshot_due(&self, at: Option<Instant>) -> bool {
        match (self.min_oneshot_start, at) {
            (Some(min_start), Some(t)) => min_start <= t,
            _ => true,
        }
    }

    /// [`Self::has_due_oneshot`] as demand: a covered window asks for no
    /// frame for a one-shot it cannot show (review S3). Its first frame back
    /// writes every one-shot's value at that frame's time, and those that
    /// ended meanwhile settle and retire in it.
    fn oneshot_demand(&self, at: Option<Instant>) -> bool {
        !self.occluded && self.has_due_oneshot(at)
    }

    /// Whether any registered animation wants a frame right now at `at`.
    ///
    /// Returns `false` while occluded (for loops), while a loop is culled out
    /// of view (`N6`), while waiting between perceptual steps (`t < due`,
    /// `N4`), or before a delayed one-shot's `start` time (`N4`). An active
    /// palette cross-fade wants every frame until it ends.
    pub(crate) fn wants_frame(&self, at: Option<Instant>) -> bool {
        if self.palette_active || self.oneshot_demand(at) {
            return true;
        }
        if self.visible_ambient_count == 0 || self.occluded {
            return false;
        }
        if self.unsampled_hidden {
            return self.unwritten_paused_rest_count > 0;
        }
        if self.is_ambient_paused(at) {
            return self.unwritten_paused_rest_count > 0;
        }
        if self.needs_initial_count > 0 {
            return true;
        }
        match (self.next_loop_due, at) {
            (Some(due), Some(t)) => due <= t,
            _ => false,
        }
    }

    /// Highest [`DemandClass`] demanded by currently due animations at `at`.
    pub(crate) fn pending_class(&self, at: Option<Instant>) -> DemandClass {
        let palette = |class: DemandClass| {
            if self.palette_active {
                class.max(DemandClass::Decorative)
            } else {
                class
            }
        };
        if self.entries.is_empty() {
            return palette(DemandClass::None);
        }
        let mut class = DemandClass::None;
        if self.oneshot_demand(at) {
            if self.essential_oneshot_count == 0 {
                class = DemandClass::Decorative;
            } else if at.is_some() || self.hidden_oneshot_count > 0 {
                let mut essential_due = false;
                for entry in &self.entries {
                    let due = match &entry.kind {
                        _ if entry.hidden => false,
                        AnimKind::OneShot { value } => at.is_none_or(|t| value.start() <= t),
                        AnimKind::Pending { .. } => true,
                        AnimKind::Ambient { .. } => false,
                    };
                    if due && entry.activity == Activity::Essential {
                        essential_due = true;
                        break;
                    }
                }
                class = if essential_due {
                    DemandClass::Essential
                } else {
                    DemandClass::Decorative
                };
            } else {
                return DemandClass::Essential;
            }
            if class == DemandClass::Essential {
                return class;
            }
        }
        if !self.occluded && self.visible_ambient_count > 0 {
            let ambient_due = if self.unsampled_hidden || self.is_ambient_paused(at) {
                self.unwritten_paused_rest_count > 0
            } else {
                self.needs_initial_count > 0
                    || self
                        .next_loop_due
                        .is_some_and(|due| at.is_some_and(|t| due <= t))
            };
            if ambient_due {
                class = class.max(DemandClass::Ambient);
            }
        }
        palette(class)
    }

    /// Next **present** instant at which an animation needs a frame, given
    /// current time `now`:
    /// - `Some(now)` if any active one-shot has `start <= now`, or (while
    ///   visible) a loop owes an initial draw or paused-rest write;
    /// - `Some(start)` if only delayed one-shots (`start > now`) are live (`N4`);
    /// - `Some(due.max(now))` for perceptual-step loops and opt-in idle-timeout
    ///   hide deadlines (`N11`);
    /// - `None` when idle, occluded or culled with no one-shots, all loops are
    ///   paused at rest, or all loops are sub-perceptual with no timeout.
    ///
    /// An active palette cross-fade answers `Some(now)`: every other deadline
    /// is at least `now`, so it is the earliest.
    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if self.palette_active {
            return Some(now);
        }
        let oneshot_dl = if !self.has_shown_oneshots() || self.occluded {
            // Review S3 / F-622: covered windows and all-hidden one-shots have no one-shot deadline.
            None
        } else if self.hidden_oneshot_count > 0 {
            self.shown_oneshot_deadline(now)
        } else if self.pending_count > 0 {
            Some(now)
        } else {
            Some(self.min_oneshot_start.map_or(now, |s| s.max(now)))
        };
        let loop_dl = if self.visible_ambient_count == 0 || self.occluded {
            None
        } else if self.unsampled_hidden || self.is_ambient_paused(Some(now)) {
            (self.unwritten_paused_rest_count > 0).then_some(now)
        } else if self.needs_initial_count > 0 {
            Some(now)
        } else {
            let mut dl = self.next_loop_due.map(|due| due.max(now));
            if let (Some(timeout), Some(last)) = (self.ambient_idle_timeout, self.last_user_input) {
                let hide_at = last.checked_add(timeout).map_or(now, |t| t.max(now));
                dl = Some(dl.map_or(hide_at, |cur| cur.min(hide_at)));
            }
            dl
        };
        match (oneshot_dl, loop_dl) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Prepare active animations before the `PROPS` pass of a frame sampled at
    /// `sample_time`, invoking `mark_props(node)` for each node whose `Props`
    /// lane must run this frame.
    ///
    /// - Delayed one-shots (`start > sample_time`) do not wake until `start`
    ///   arrives (`N4`).
    /// - Unsampled `Phases::frame()` (`sample_time == None`) snaps/retires
    ///   one-shots and hides loops once (`N2b`) so untimed hosts never wedge.
    /// - A `min` a removal left stale is rebuilt first (review S1), then
    ///   staged one-shots (review N3) are stamped from `sample_time`.
    /// - Culled out-of-view loops (`N6`) are skipped completely.
    /// - Only due loops run `Props` and re-solve their next step (review S2):
    ///   a loop's due time is the absolute time of its next quantization
    ///   crossing and its body reads the quantized value, so before that time
    ///   its output is bit-identical whether or not the frame draws. A loop
    ///   with no due time never changes at this scale; an opaque `spec: None`
    ///   loop is due every refresh. A frame with no loop due walks no loop.
    pub(crate) fn prepare_props(
        &mut self,
        sample_time: Option<Instant>,
        scale: f32,
        mut mark_props: impl FnMut(NodeId),
    ) {
        self.current_sample_time = sample_time;
        self.refresh_caches();
        if !self.staged.is_empty() {
            self.stamp_staged(sample_time, scale);
        }
        if self.entries.is_empty() {
            self.ambient_active_this_frame = false;
            return;
        }
        if let Some(t) = sample_time
            && self.ambient_idle_timeout.is_some()
            && self.last_user_input.is_none()
        {
            self.last_user_input = Some(t);
        }

        // `stamp_staged` left no staged one-shot. Hidden one-shots skip `Props`
        // work until shown (F-627); when some are hidden, walk out of line so
        // the zero-hidden hot loop stays bit-identical and keeps `mark_props`
        // at one call site.
        if self.has_shown_oneshots() && self.stamped_oneshot_due(sample_time) {
            if self.hidden_oneshot_count > 0 {
                self.mark_shown_oneshots(sample_time, &mut mark_props);
            } else {
                for entry in &self.entries {
                    if let AnimKind::OneShot { value } = &entry.kind
                        && sample_time.is_none_or(|t| value.start() <= t)
                    {
                        mark_props(entry.node);
                    }
                }
            }
        }

        if self.visible_ambient_count == 0 || self.occluded {
            self.ambient_active_this_frame = false;
            return;
        }

        let Some(now) = sample_time else {
            // N2b: unsampled `Phases::frame()` hides loops and clears
            // `needs_initial` so untimed hosts never spin `wants_frame()`.
            self.ambient_active_this_frame = false;
            self.unsampled_hidden = true;
            for entry in &mut self.entries {
                if let AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    next_due,
                    culled,
                    ..
                } = &mut entry.kind
                {
                    *needs_initial = false;
                    *next_due = None;
                    if !*culled && !*paused_rest_written {
                        mark_props(entry.node);
                    }
                }
            }
            self.recompute_caches();
            return;
        };

        if self.unsampled_hidden {
            self.unsampled_hidden = false;
            if !self.is_ambient_paused(Some(now)) {
                for entry in &mut self.entries {
                    if let AnimKind::Ambient {
                        paused_rest_written,
                        needs_initial,
                        next_due,
                        culled,
                        ..
                    } = &mut entry.kind
                    {
                        *paused_rest_written = false;
                        *needs_initial = !*culled;
                        *next_due = None;
                    }
                }
                self.recompute_caches();
            }
        }

        let ambient_paused = self.is_ambient_paused(Some(now));
        self.ambient_active_this_frame = !ambient_paused;
        if ambient_paused {
            if self.unwritten_paused_rest_count > 0 {
                for entry in &self.entries {
                    if let AnimKind::Ambient {
                        paused_rest_written: false,
                        culled: false,
                        ..
                    } = entry.kind
                    {
                        mark_props(entry.node);
                    }
                }
            }
            return;
        }

        let loop_due =
            self.needs_initial_count > 0 || self.next_loop_due.is_some_and(|due| now >= due);
        if loop_due {
            self.step_due_loops(now, scale, &mut mark_props);
        }
    }

    /// Cold path of [`Self::prepare_props`] when both hidden and shown
    /// one-shots exist (F-627): marks only non-hidden due one-shots.
    #[cold]
    #[inline(never)]
    fn mark_shown_oneshots(
        &self,
        sample_time: Option<Instant>,
        mark_props: &mut impl FnMut(NodeId),
    ) {
        for entry in &self.entries {
            if !entry.hidden
                && let AnimKind::OneShot { value } = &entry.kind
                && sample_time.is_none_or(|t| value.start() <= t)
            {
                mark_props(entry.node);
            }
        }
    }

    /// The due-loop walk of [`Self::prepare_props`] (review S2): mark and
    /// re-solve the visible loops that are due at `now`, keep the due time of
    /// the rest, and store the earliest as the next loop wake.
    ///
    /// Out of line on purpose: inlined, the loop solver's float registers
    /// join `Phases::lanes_with_anim`'s saves, which cost every one-shot
    /// frame 14 instructions (`widgets/release_ease_1k`, measured).
    #[inline(never)]
    fn step_due_loops(&mut self, now: Instant, scale: f32, mark_props: &mut impl FnMut(NodeId)) {
        let (mut earliest, mut ties) = (None, 0);
        for entry in &mut self.entries {
            if let AnimKind::Ambient {
                phase_origin,
                spec,
                needs_initial,
                next_due,
                culled,
                ..
            } = &mut entry.kind
            {
                if *culled {
                    continue;
                }
                if !*needs_initial && spec.is_some() {
                    match *next_due {
                        // Not due: same quantized value, same due time.
                        Some(due) if now < due => {
                            fold_min(&mut earliest, &mut ties, due);
                            continue;
                        }
                        // Never changes at this scale (re-solved on a scale change).
                        None => continue,
                        Some(_) => {}
                    }
                }
                mark_props(entry.node);
                *needs_initial = false;
                let next = loop_next_wake_policy(*spec, *phase_origin, now, scale);
                *next_due = next;
                if let Some(d) = next {
                    fold_min(&mut earliest, &mut ties, d);
                }
            }
        }
        self.needs_initial_count = 0;
        self.next_loop_due = earliest;
        self.next_loop_due_ties = ties;
    }

    /// Retire settled one-shot animations and mark paused ambient rest writes
    /// complete after the `PROPS` pass finishes.
    ///
    /// Fast early return when no one-shots exist and no ambient hide pass ran
    /// (`N8`).
    pub(crate) fn finish_props(&mut self, sample_time: Option<Instant>, scale: f32) {
        if self.entries.is_empty() {
            return;
        }
        // The count first: it is 0 on every frame but a pause's first.
        let hiding_ambient = self.unwritten_paused_rest_count > 0
            && !self.occluded
            && (sample_time.is_none() || self.is_ambient_paused(sample_time));
        if !self.has_shown_oneshots() && !hiding_ambient {
            return;
        }
        if self.hidden_oneshot_count > 0 {
            self.finish_props_with_hidden(sample_time, scale, hiding_ambient);
            return;
        }
        let mut mutated = false;
        let mut i = 0;
        while i < self.entries.len() {
            let remove = match &mut self.entries[i].kind {
                AnimKind::OneShot { value } => match sample_time {
                    Some(t) => value.is_settled(t, scale),
                    // Unsampled `Phases::frame()` samples one-shots at their exact end
                    // values, so retire them in the same pass instead of wedging `wants_frame()`.
                    None => true,
                },
                // `prepare_props` stamped every staged one-shot.
                AnimKind::Pending { .. } => {
                    debug_assert!(false, "a staged one-shot outlived prepare_props");
                    false
                }
                AnimKind::Ambient {
                    paused_rest_written,
                    culled,
                    ..
                } => {
                    if hiding_ambient && !*culled && !*paused_rest_written {
                        *paused_rest_written = true;
                        mutated = true;
                    }
                    false
                }
            };
            if remove {
                let _ = self.remove_at(i);
                mutated = true;
            } else {
                i += 1;
            }
        }
        if mutated {
            self.recompute_caches();
            self.debug_assert_invariants();
        }
    }

    /// Cold path of [`Self::finish_props`] when at least one hidden one-shot
    /// exists (F-627): keeps hidden one-shots unretired until their node is
    /// shown so the show frame delivers their final value (and any post-Props
    /// resting `request_paint`) once before retiring them.
    #[cold]
    #[inline(never)]
    fn finish_props_with_hidden(
        &mut self,
        sample_time: Option<Instant>,
        scale: f32,
        hiding_ambient: bool,
    ) {
        let mut mutated = false;
        let mut i = 0;
        while i < self.entries.len() {
            let entry = &mut self.entries[i];
            let remove = match &mut entry.kind {
                AnimKind::OneShot { value } => {
                    !entry.hidden
                        && match sample_time {
                            Some(t) => value.is_settled(t, scale),
                            None => true,
                        }
                }
                AnimKind::Pending { .. } => {
                    debug_assert!(false, "a staged one-shot outlived prepare_props");
                    false
                }
                AnimKind::Ambient {
                    paused_rest_written,
                    culled,
                    ..
                } => {
                    if hiding_ambient && !*culled && !*paused_rest_written {
                        *paused_rest_written = true;
                        mutated = true;
                    }
                    false
                }
            };
            if remove {
                let _ = self.remove_at(i);
                mutated = true;
            } else {
                i += 1;
            }
        }
        if mutated {
            self.recompute_caches();
            self.debug_assert_invariants();
        }
    }

    /// Sample `(value, velocity)` for `(node, channel)` at the current frame's
    /// planned `sample_time` and `scale`.
    #[must_use]
    pub(crate) fn sample(&self, node: NodeId, channel: u16, scale: f32) -> Option<(f32, f32)> {
        let idx = self.find(node, channel)?;
        match &self.entries[idx].kind {
            AnimKind::OneShot { value } => match self.current_sample_time {
                Some(t) => Some(value.sample(t, scale)),
                None => Some((value.target(), 0.0)),
            },
            // `prepare_props` stamps every staged one-shot before `Props`,
            // the only reader (`PropsCx`).
            AnimKind::Pending { .. } | AnimKind::Ambient { .. } => None,
        }
    }

    /// Whether the one-shot animation on `(node, channel)` is settled (or
    /// absent) at the current frame's planned `sample_time`.
    #[must_use]
    pub(crate) fn is_settled(&self, node: NodeId, channel: u16, scale: f32) -> bool {
        let Some(idx) = self.find(node, channel) else {
            return true;
        };
        match &self.entries[idx].kind {
            AnimKind::OneShot { value } => self
                .current_sample_time
                .is_none_or(|t| value.is_settled(t, scale)),
            // Never staged here: `prepare_props` stamped it before `Props`.
            AnimKind::Pending { .. } | AnimKind::Ambient { .. } => false,
        }
    }

    /// Elapsed duration since `phase_origin` for an active looping animation on
    /// `(node, channel)`, or `None` when paused/occluded or absent.
    #[must_use]
    pub(crate) fn ambient_elapsed(&self, node: NodeId, channel: u16) -> Option<Duration> {
        if !self.ambient_active_this_frame {
            return None;
        }
        let now = self.current_sample_time?;
        let idx = self.find(node, channel)?;
        match self.entries[idx].kind {
            AnimKind::Ambient { phase_origin, .. } => {
                Some(now.saturating_duration_since(phase_origin))
            }
            AnimKind::OneShot { .. } | AnimKind::Pending { .. } => None,
        }
    }

    /// Exact normalized cycle phase in `[0.0, 1.0)` computed in `u128`/`f64`
    /// (zero uptime precision loss) for an active looping animation.
    #[must_use]
    pub(crate) fn ambient_phase(
        &self,
        node: NodeId,
        channel: u16,
        period: Duration,
    ) -> Option<f32> {
        let period_ns = period.as_nanos();
        if period_ns == 0 {
            return None;
        }
        let elapsed = self.ambient_elapsed(node, channel)?;
        let rem_ns = elapsed.as_nanos() % period_ns;
        Some(((rem_ns as f64) / (period_ns as f64)) as f32)
    }

    /// Sample the quantized closed-form [`LoopSpec`] value for an active
    /// visible looping animation registered via `register_loop`, or `None` when
    /// paused, occluded, culled, or absent (`N7`).
    #[must_use]
    pub(crate) fn loop_value(&self, node: NodeId, channel: u16, scale: f32) -> Option<f32> {
        if !self.ambient_active_this_frame {
            return None;
        }
        let now = self.current_sample_time?;
        let idx = self.find(node, channel)?;
        match self.entries[idx].kind {
            AnimKind::Ambient {
                phase_origin,
                spec: Some(spec),
                culled: false,
                ..
            } => Some(spec.sample_quantized(now.saturating_duration_since(phase_origin), scale)),
            _ => None,
        }
    }

    pub(crate) fn seed_ambient_user_input(&mut self, last_user_activity: Option<Instant>) {
        if let Some(activity) = last_user_activity {
            self.last_user_input = Some(match self.last_user_input {
                Some(prev) if prev > activity => prev,
                _ => activity,
            });
        }
    }
}

/// Newly registered loop nodes tracked individually before falling back to a
/// full visibility sync (F-631): a third distinct node in one frame
/// overflows the log, and the next sync tests every loop.
const DIRTY_LOOP_LOG: usize = 2;

/// Bits `0..17` of [`LoopIndex::own`] hold a node's own `AnimTable` ambient
/// loop count (`0..=65_536` covers every `u16` channel); bits `17..32` hold
/// its own `BandTable` ambient loop count (`0..=256` covers every `u8` slot).
const OWN_ANIM_MASK: u32 = (1 << 17) - 1;
const OWN_BAND_SHIFT: u32 = 17;

/// Per-node ambient and overlay-band loop counts (F-631), stored inside
/// `Box<AnimState>` (zero inline bytes on `Tree`/`Phases`).
///
/// Exact on every registration, replacement, cancellation, retirement and
/// unmount, so `Phases::sync_loop_visibility` and
/// `Phases::sync_loop_visibility_after_props` skip subtrees holding no loops.
#[derive(Debug)]
pub(crate) struct LoopIndex {
    /// Total ambient + band loops in each node's subtree, its own included.
    /// Reserved for `Config::nodes` and grown with the node slots at mount
    /// ([`Self::grow_to`]), so a registration never grows it.
    below: Vec<u32>,
    /// Own loop counts per node, packed as `(own_band << 17) | own_anim`.
    /// Reserved and grown as `below` is.
    own: Vec<u32>,
    /// Logical viewport every loop's visibility was last tested at.
    tested_viewport: Size,
    /// Distinct nodes with newly registered loops awaiting a visibility test.
    dirty_nodes: [u32; DIRTY_LOOP_LOG],
    dirty_len: u8,
    dirty_overflow: bool,
    #[cfg(test)]
    pub(crate) vis_climbs: u64,
    #[cfg(test)]
    pub(crate) vis_walked: u64,
    #[cfg(test)]
    pub(crate) vis_whole_syncs: u64,
    #[cfg(test)]
    pub(crate) force_whole_vis_sync: bool,
}

impl LoopIndex {
    fn new(nodes: usize) -> Self {
        Self {
            below: Vec::with_capacity(nodes),
            own: Vec::with_capacity(nodes),
            tested_viewport: Size::new(0.0, 0.0),
            dirty_nodes: [0; DIRTY_LOOP_LOG],
            dirty_len: 0,
            dirty_overflow: false,
            #[cfg(test)]
            vis_climbs: 0,
            #[cfg(test)]
            vis_walked: 0,
            #[cfg(test)]
            vis_whole_syncs: 0,
            #[cfg(test)]
            force_whole_vis_sync: false,
        }
    }

    #[inline]
    pub(crate) fn below(&self, node: NodeId) -> u32 {
        self.below_at(node.index())
    }

    #[inline]
    pub(crate) fn below_at(&self, index: u32) -> u32 {
        self.below.get(index as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn own_anim_at(&self, index: u32) -> u32 {
        self.own.get(index as usize).copied().unwrap_or(0) & OWN_ANIM_MASK
    }

    #[inline]
    pub(crate) fn own_band_at(&self, index: u32) -> u32 {
        self.own.get(index as usize).copied().unwrap_or(0) >> OWN_BAND_SHIFT
    }

    #[inline]
    pub(crate) fn own_total(&self, node: NodeId) -> u32 {
        self.own_total_at(node.index())
    }

    #[inline]
    pub(crate) fn own_total_at(&self, index: u32) -> u32 {
        let packed = self.own.get(index as usize).copied().unwrap_or(0);
        (packed & OWN_ANIM_MASK) + (packed >> OWN_BAND_SHIFT)
    }

    #[inline]
    pub(crate) fn owns_any(&self, node: NodeId) -> bool {
        self.owns_any_at(node.index())
    }

    #[inline]
    pub(crate) fn owns_any_at(&self, index: u32) -> bool {
        self.own.get(index as usize).copied().unwrap_or(0) != 0
    }

    #[inline]
    pub(crate) fn view_stale(&self, viewport: Size) -> bool {
        self.tested_viewport != viewport
    }

    #[inline]
    pub(crate) const fn set_tested_viewport(&mut self, viewport: Size) {
        self.tested_viewport = viewport;
    }

    #[inline]
    pub(crate) const fn dirty_overflow(&self) -> bool {
        self.dirty_overflow
    }

    #[inline]
    pub(crate) fn dirty_nodes(&self) -> &[u32] {
        &self.dirty_nodes[..self.dirty_len as usize]
    }

    /// The newly registered loop nodes by value, and how many of the
    /// entries are live: a copy a scoped walk keeps while it borrows the
    /// tree mutably.
    #[inline]
    pub(crate) const fn dirty_log(&self) -> ([u32; DIRTY_LOOP_LOG], usize) {
        (self.dirty_nodes, self.dirty_len as usize)
    }

    /// Hold a count for every node slot below `slots`: called where
    /// `Tree::mount` grows its own per-node vectors, so a registration
    /// (one in a frame's Props included, `PropsCx::play_band`) only writes
    /// counts and never grows them.
    pub(crate) fn grow_to(&mut self, slots: usize) {
        if self.below.len() < slots {
            self.below.resize(slots, 0);
            self.own.resize(slots, 0);
        }
    }

    /// A count written for a node its mount did not size: a broken
    /// invariant (debug builds stop here). Release builds grow, so the
    /// counts stay exact rather than dropping the write.
    #[cold]
    #[inline(never)]
    fn grow_missed(&mut self, node: NodeId) {
        debug_assert!(false, "{node:?} was mounted past the loop counts");
        self.grow_to(node.index() as usize + 1);
    }

    #[inline]
    pub(crate) const fn clear_dirty(&mut self) {
        self.dirty_len = 0;
        self.dirty_overflow = false;
    }

    pub(crate) fn note_dirty_node(&mut self, node: NodeId) {
        if self.dirty_overflow {
            return;
        }
        let idx = node.index();
        let len = self.dirty_len as usize;
        if self.dirty_nodes[..len].contains(&idx) {
            return;
        }
        if len < DIRTY_LOOP_LOG {
            self.dirty_nodes[len] = idx;
            self.dirty_len += 1;
        } else {
            self.dirty_overflow = true;
        }
    }

    pub(crate) fn add_below(&mut self, node: NodeId, by: i64) {
        let idx = node.index() as usize;
        if idx >= self.below.len() {
            self.grow_missed(node);
        }
        let below = &mut self.below[idx];
        let next = i64::from(*below) + by;
        debug_assert!(next >= 0, "{node:?} holds fewer loops than it loses");
        *below = u32::try_from(next).unwrap_or(0);
    }

    fn add_own_anim(&mut self, node: NodeId, by: i64) {
        let idx = node.index() as usize;
        if idx >= self.own.len() {
            self.grow_missed(node);
        }
        let packed = self.own[idx];
        let next = i64::from(packed & OWN_ANIM_MASK) + by;
        debug_assert!(
            (0..=i64::from(OWN_ANIM_MASK)).contains(&next),
            "{node:?} own anim loop count out of range: {next}"
        );
        self.own[idx] =
            (packed & !OWN_ANIM_MASK) | (u32::try_from(next).unwrap_or(0) & OWN_ANIM_MASK);
    }

    fn add_own_band(&mut self, node: NodeId, by: i64) {
        let idx = node.index() as usize;
        if idx >= self.own.len() {
            self.grow_missed(node);
        }
        let packed = self.own[idx];
        let next = i64::from(packed >> OWN_BAND_SHIFT) + by;
        debug_assert!(
            (0..=i64::from(u32::MAX >> OWN_BAND_SHIFT)).contains(&next),
            "{node:?} own band loop count out of range: {next}"
        );
        self.own[idx] =
            (packed & OWN_ANIM_MASK) | (u32::try_from(next).unwrap_or(0) << OWN_BAND_SHIFT);
    }

    /// Clear unmounted `node`'s own and subtree counts so a reused slot starts
    /// at 0 (F-631).
    #[inline]
    pub(crate) fn forget_node(&mut self, node: NodeId) {
        let idx = node.index() as usize;
        if let Some(below) = self.below.get_mut(idx) {
            *below = 0;
        }
        if let Some(own) = self.own.get_mut(idx) {
            *own = 0;
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn debug_below_len(&self) -> usize {
        self.below.len().max(self.own.len())
    }
}

/// Combined cold per-window animation and overlay-band state owned inside
/// `Tree::anim: Box<AnimState>` (adds zero inline bytes to `Tree`/`Phases`
/// while permitting disjoint `&AnimTable` and `&mut BandTable` borrows during
/// `Props`).
#[derive(Debug)]
pub(crate) struct AnimState {
    pub(crate) table: AnimTable,
    pub(crate) band: BandTable,
    pub(crate) loops: LoopIndex,
    /// Series ranges and plot rows (`PropsCx::set_points`).
    pub(crate) ranges: RangeTable,
}

impl AnimState {
    pub(crate) fn new(nodes: usize) -> Self {
        Self {
            table: AnimTable::new(nodes),
            band: BandTable::new(),
            loops: LoopIndex::new(nodes),
            ranges: RangeTable::default(),
        }
    }

    pub(crate) const fn has_ambient(&self) -> bool {
        self.table.has_ambient() || self.band.has_ambient()
    }

    #[inline]
    pub(crate) const fn total_ambient_count(&self) -> usize {
        self.table.ambient_count() + self.band.ambient_count()
    }

    /// Adjust `node` and its ancestors' loop counts after an `AnimTable`
    /// ambient loop change of `delta` (`!= 0`; F-631). Out of line so one-shot
    /// registration keeps its hot path untouched.
    #[cold]
    #[inline(never)]
    pub(crate) fn update_anim_loop_counts(&mut self, table: &NodeTable, node: NodeId, delta: i64) {
        self.loops.add_own_anim(node, delta);
        for id in table.ancestors(node) {
            self.loops.add_below(id, delta);
        }
        if !self.has_ambient() {
            self.loops.clear_dirty();
        }
    }

    /// Adjust `node` and its ancestors' loop counts after a `BandTable`
    /// ambient loop change of `delta` (`!= 0`; F-631).
    #[cold]
    #[inline(never)]
    pub(crate) fn update_band_loop_counts(&mut self, table: &NodeTable, node: NodeId, delta: i64) {
        self.loops.add_own_band(node, delta);
        for id in table.ancestors(node) {
            self.loops.add_below(id, delta);
        }
        if !self.has_ambient() {
            self.loops.clear_dirty();
        }
    }

    /// Mark `node` as having a newly registered loop awaiting a visibility
    /// test, without forcing a full scan of every other loop (F-631).
    #[inline]
    pub(crate) fn note_loop_dirty(&mut self, node: NodeId) {
        self.loops.note_dirty_node(node);
        self.table.mark_vis_dirty();
    }

    /// Re-test ambient and/or band loops owned by `node` against `in_view`,
    /// returning `(anim_changed, band_changed)` (F-631).
    #[inline]
    pub(crate) fn retest_loop_node(&mut self, node: NodeId, in_view: bool) -> (bool, bool) {
        let idx = node.index();
        let a = if self.loops.own_anim_at(idx) > 0 {
            self.table.retest_node(node, in_view)
        } else {
            false
        };
        let b = if self.loops.own_band_at(idx) > 0 {
            self.band.retest_node(node, in_view)
        } else {
            false
        };
        (a, b)
    }

    pub(crate) fn needs_frame_pass(&self) -> bool {
        self.table.needs_frame_pass()
            || self.band.needs_frame_pass(
                self.table.is_occluded(),
                self.table.effective_mode,
                self.table.is_idle_timed_out(self.table.last_sample_time()),
                self.table.ambient_idle_timeout().is_some()
                    && self.table.last_user_input().is_some(),
            )
    }

    pub(crate) const fn is_unsampled_hidden(&self) -> bool {
        self.table.is_unsampled_hidden() || self.band.is_unsampled_hidden()
    }

    pub(crate) fn resume_from_unsampled(&mut self) {
        self.table.resume_from_unsampled();
        self.band.resume_from_unsampled(self.table.effective_mode);
    }

    pub(crate) fn on_scale_change(&mut self, scale: f32) {
        self.table.on_scale_change();
        self.band.on_scale_change(scale);
    }

    /// Update out-of-view culling for both `AnimTable` and `BandTable` loops
    /// (`N6`). Returns `(anim_changed, band_changed)`.
    ///
    /// Out of line (F-631): inlined into its one caller, the whole sync, it
    /// kept the view test's six arguments in saved registers and moved each
    /// into place per loop; out of line it loads them in pairs, three
    /// instructions a loop fewer (`core/loop_move_all`).
    #[inline(never)]
    pub(crate) fn update_visibility(
        &mut self,
        mut is_visible: impl FnMut(NodeId) -> bool,
    ) -> (bool, bool) {
        let a = self.table.update_visibility(&mut is_visible);
        let b = self.band.update_visibility(&mut is_visible);
        (a, b)
    }

    pub(crate) fn set_motion_mode(&mut self, mode: MotionMode) -> MotionMode {
        let prev = self.table.effective_mode;
        let next = self.table.set_motion_mode(mode);
        if next != prev {
            self.band.on_motion_mode(next);
        }
        next
    }

    pub(crate) fn set_motion_cap(&mut self, cap: MotionMode) -> MotionMode {
        let prev = self.table.effective_mode;
        let next = self.table.set_motion_cap(cap);
        if next != prev {
            self.band.on_motion_mode(next);
        }
        next
    }

    pub(crate) fn set_occluded(&mut self, occluded: bool) -> bool {
        let changed = self.table.set_occluded(occluded);
        if changed {
            self.band.on_occluded(occluded, self.table.effective_mode);
        }
        changed
    }

    pub(crate) fn set_ambient_idle_timeout(&mut self, timeout: Option<Duration>) {
        self.table.set_ambient_idle_timeout(timeout);
        if timeout.is_none() {
            let _ = self.band.on_ambient_wake(self.table.effective_mode);
        }
    }

    /// Guarded input hook (`N1`/`N8`): fast no-op when `ambient_idle_timeout`
    /// is `None`, and only wakes loops that were actually idle-hidden.
    pub(crate) fn note_user_input(&mut self, now: Instant) -> bool {
        if self.table.ambient_idle_timeout().is_none() {
            return false;
        }
        let woke_anim = self.table.note_user_input(now);
        let woke_band = self.band.on_ambient_wake(self.table.effective_mode);
        woke_anim || woke_band
    }

    pub(crate) fn wants_frame(&self, at: Option<Instant>) -> bool {
        let occluded = self.table.is_occluded();
        let ambient_paused = self.table.is_ambient_paused(at);
        self.table.wants_frame(at) || self.band.wants_frame(at, occluded, ambient_paused)
    }

    /// The overlay band's share of [`Self::wants_frame`].
    pub(crate) fn band_wants_frame(&self, at: Option<Instant>) -> bool {
        let occluded = self.table.is_occluded();
        let ambient_paused = self.table.is_ambient_paused(at);
        self.band.wants_frame(at, occluded, ambient_paused)
    }

    pub(crate) fn pending_class(&self, at: Option<Instant>) -> DemandClass {
        let occluded = self.table.is_occluded();
        let ambient_paused = self.table.is_ambient_paused(at);
        self.table
            .pending_class(at)
            .max(self.band.pending_class(at, occluded, ambient_paused))
    }

    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let occluded = self.table.is_occluded();
        let ambient_paused = self.table.is_ambient_paused(Some(now));
        let idle_hide_at = if self.band.has_visible_ambient() {
            match (
                self.table.ambient_idle_timeout(),
                self.table.last_user_input(),
            ) {
                (Some(timeout), Some(last)) => Some(last.checked_add(timeout).unwrap_or(now)),
                _ => None,
            }
        } else {
            None
        };
        let a = self.table.next_deadline(now);
        let b = self
            .band
            .next_deadline(now, occluded, ambient_paused, idle_hide_at);
        match (a, b) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        }
    }

    pub(crate) fn publish_band(
        &mut self,
        full: bool,
        sample_time: Option<Instant>,
        frame_drawing: bool,
        delta: &mut kui_records::FrameDelta,
    ) -> bool {
        if let Some(t) = sample_time
            && self.band.has_ambient()
            && self.table.ambient_idle_timeout().is_some()
            && self.table.last_user_input().is_none()
        {
            self.table.last_user_input = Some(t);
        }
        if let Some(t) = sample_time {
            self.table.derive_host_ns(t, delta);
        }
        let occluded = self.table.is_occluded();
        let ambient_paused = self.table.is_ambient_paused(sample_time);
        self.band.publish(
            BandPublish {
                full,
                occluded,
                ambient_paused,
                frame_drawing,
            },
            sample_time,
            delta,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_endpoints_monotonicity_and_bezier_accuracy() {
        for curve in [
            Curve::Linear,
            Curve::EaseOut,
            Curve::EaseInOut,
            Curve::EASE,
            Curve::CubicBezier([0.2, 0.0, 0.0, 1.0]),
            Curve::Snap,
        ] {
            assert_eq!(curve.sample(-1.0), 0.0);
            assert_eq!(curve.sample(0.0), 0.0);
            assert_eq!(curve.sample(f32::NAN), 0.0);
            assert_eq!(curve.sample(1.0), 1.0);
            assert_eq!(curve.sample(2.0), 1.0);
            let mut prev = 0.0_f32;
            for step in 1..=100 {
                let t = step as f32 / 100.0;
                let y = curve.sample(t);
                assert!(
                    y >= prev - 1e-5,
                    "{curve:?} non-monotonic at t={t}: {y} < {prev}"
                );
                prev = y;
            }
        }
        assert!((Curve::Linear.sample(0.37) - 0.37).abs() < 1e-6);
        assert_eq!(Curve::Snap.sample(0.001), 1.0);
        assert!((Curve::EaseInOut.sample(0.5) - 0.5).abs() < 1e-4);
        assert!(Curve::EaseOut.sample(0.5) > 0.65);
        let overshoot = Curve::CubicBezier([0.34, 1.56, 0.64, 1.0]);
        assert!(overshoot.sample(0.7) > 1.0);
    }

    #[test]
    fn track_sampling_settle_retarget_and_duration_max_overflow_parity() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(200);
        let mut tr = Track::new(10.0, 110.0, t0, dur, Curve::EaseOut);
        assert_eq!(tr.sample(t0), 10.0);
        assert!(!tr.is_settled(t0));
        let mid_t = t0 + Duration::from_millis(80);
        let mid_val = tr.sample(mid_t);
        assert!(mid_val > 10.0 && mid_val < 110.0);

        tr.retarget(0.0, mid_t, Duration::from_millis(160), Curve::EaseInOut);
        assert_eq!(tr.from(), mid_val);
        assert_eq!(tr.sample(mid_t), mid_val);
        assert!(!tr.is_settled(mid_t + Duration::from_millis(159)));
        assert!(tr.is_settled(mid_t + Duration::from_millis(160)));
        assert_eq!(tr.sample(mid_t + Duration::from_millis(160)), 0.0);
        assert_eq!(tr.sample(mid_t + Duration::from_millis(500)), 0.0);

        // S-anim R7: `Duration::MAX` overflow must agree between `is_settled` and `sample`.
        let hold = Track::new(0.0, 1.0, t0, Duration::MAX, Curve::Linear);
        assert!(!hold.is_settled(t0));
        assert!(!hold.is_settled(t0 + Duration::from_secs(10)));
        assert_eq!(hold.sample(t0), 0.0);
        assert!(hold.sample(t0 + Duration::from_secs(10)) < 1e-6);
    }

    #[test]
    fn spring_regimes_scale_settle_threshold_and_c1_retarget() {
        let t0 = Instant::now();
        for (name, cfg) in [
            ("underdamped", SpringConfig::new(250.0, 18.0)),
            ("critically_damped", SpringConfig::new(400.0, 40.0)),
            ("overdamped", SpringConfig::new(200.0, 50.0)),
        ] {
            let s = Spring::new(0.0, 0.0, 100.0, t0, cfg);
            let (p0, v0) = s.sample(t0, 1.0);
            assert!((p0 - 0.0).abs() < 1e-4, "{name}: {p0}");
            assert!((v0 - 0.0).abs() < 1e-4, "{name}: {v0}");
            assert!(!s.is_settled(t0 + Duration::from_millis(20), 1.0));
            assert!(
                (s.settle_threshold(2.0) - 0.5 * s.settle_threshold(1.0)).abs() < 1e-6,
                "{name}: settle threshold must scale by 1/scale"
            );
            let mut settled_at_1x = None;
            let mut settled_at_2x = None;
            for ms in 1..=4_000 {
                let t = t0 + Duration::from_millis(ms);
                if settled_at_1x.is_none() && s.is_settled(t, 1.0) {
                    settled_at_1x = Some(ms);
                }
                if settled_at_2x.is_none() && s.is_settled(t, 2.0) {
                    settled_at_2x = Some(ms);
                }
            }
            let s1 = settled_at_1x.expect("1x settles in finite time");
            let s2 = settled_at_2x.expect("2x settles in finite time");
            assert!(
                s2 > s1,
                "{name}: 2x tighter 1/scale threshold settles strictly later than 1x ({s2} <= {s1})"
            );
            assert_eq!(
                s.sample(t0 + Duration::from_millis(s2), 2.0),
                (100.0, 0.0),
                "{name}: settled sample returns exact target"
            );
        }

        let mut s = Spring::new(0.0, 0.0, 100.0, t0, SpringConfig::SNAPPY);
        let mid = t0 + Duration::from_millis(40);
        let (p_before, v_before) = s.sample(mid, 2.0);
        assert!(v_before > 10.0, "moving toward 100: v={v_before}");
        s.retarget(0.0, mid, 2.0);
        let (p_after, v_after) = s.sample(mid, 2.0);
        assert!((p_after - p_before).abs() < 1e-4);
        assert!((v_after - v_before).abs() < 1e-4);
    }

    #[test]
    fn loop_spec_perceptual_step_solver_is_exact_across_waves() {
        // Slow ±5% opacity cosine over 2 s: solves exact quantization-boundary
        // crossings `(k ± 0.5) * q`, so `t + dt - 1ns` stays in bucket `k` and
        // `t + dt` enters a new bucket.
        let slow = LoopSpec::new(
            LoopWave::Cosine {
                from: 0.50,
                to: 0.60,
            },
            Duration::from_secs(2),
            PerceptualQuantum::Color8Bit,
        );
        let dt_peak = slow.next_change_after(Duration::ZERO, 1.0).unwrap();
        assert!(
            dt_peak > Duration::from_millis(80) && dt_peak < Duration::from_millis(135),
            "peak dt={dt_peak:?}"
        );
        assert_eq!(
            slow.sample_quantized(Duration::ZERO, 1.0),
            slow.sample_quantized(dt_peak - Duration::from_nanos(1), 1.0)
        );
        assert_ne!(
            slow.sample_quantized(Duration::ZERO, 1.0),
            slow.sample_quantized(dt_peak, 1.0)
        );

        let t_mid = Duration::from_millis(500);
        let dt_edge = slow.next_change_after(t_mid, 1.0).unwrap();
        assert_eq!(
            slow.sample_quantized(t_mid, 1.0),
            slow.sample_quantized(t_mid + dt_edge - Duration::from_nanos(1), 1.0)
        );
        assert_ne!(
            slow.sample_quantized(t_mid, 1.0),
            slow.sample_quantized(t_mid + dt_edge, 1.0)
        );
        // Full bucket crossing right after entering the new bucket at peak slope (~25 ms).
        let dt_full_bucket = slow.next_change_after(t_mid + dt_edge, 1.0).unwrap();
        assert!(
            dt_full_bucket > Duration::from_millis(20)
                && dt_full_bucket < Duration::from_millis(30),
            "full bucket slope dt={dt_full_bucket:?}"
        );

        // Fast full-range cosine: wakes faster than a 120 Hz frame -> runs at full native refresh.
        let fast = LoopSpec::new(
            LoopWave::Cosine { from: 0.0, to: 1.0 },
            Duration::from_millis(500),
            PerceptualQuantum::Color8Bit,
        );
        let dt_fast = fast
            .next_change_after(Duration::from_millis(125), 1.0)
            .unwrap();
        assert!(dt_fast < Duration::from_millis(2), "fast dt={dt_fast:?}");

        // Sub-perceptual swing inside a single quantization bucket: never wakes.
        let invisible = LoopSpec::new(
            LoopWave::Cosine {
                from: 0.501,
                to: 0.502,
            },
            Duration::from_secs(1),
            PerceptualQuantum::Color8Bit,
        );
        assert_eq!(invisible.next_change_after(Duration::ZERO, 1.0), None);

        // Blink (500 ms caret toggle): wakes strictly on the 500 ms edges.
        let caret = LoopSpec::new(
            LoopWave::Blink {
                from: 1.0,
                to: 0.0,
                duty: 0.5,
            },
            Duration::from_secs(1),
            PerceptualQuantum::Color8Bit,
        );
        assert_eq!(
            caret.next_change_after(Duration::ZERO, 1.0),
            Some(Duration::from_millis(500))
        );
        assert_eq!(caret.sample(Duration::from_millis(499)), 1.0);
        assert_eq!(caret.sample(Duration::from_millis(500)), 0.0);
        assert_eq!(
            caret.next_change_after(Duration::from_millis(500), 1.0),
            Some(Duration::from_millis(500))
        );

        // N10: 1 ns Blink period returns None and never panics.
        let blink_1ns = LoopSpec::new(
            LoopWave::Blink {
                from: 1.0,
                to: 0.0,
                duty: 0.5,
            },
            Duration::from_nanos(1),
            PerceptualQuantum::Color8Bit,
        );
        assert_eq!(blink_1ns.next_change_after(Duration::ZERO, 1.0), None);

        // QuarterDevicePx halves its crossing times at 2x scale (first boundary at 0.5*q, then full q).
        let slide = LoopSpec::new(
            LoopWave::Triangle {
                from: 0.0,
                to: 10.0,
            },
            Duration::from_secs(2),
            PerceptualQuantum::QuarterDevicePx,
        );
        let dt_1x_first = slide.next_change_after(Duration::ZERO, 1.0).unwrap();
        let dt_2x_first = slide.next_change_after(Duration::ZERO, 2.0).unwrap();
        assert_eq!(dt_1x_first, Duration::from_micros(12_500));
        assert_eq!(dt_2x_first, Duration::from_micros(6_250));
        let dt_1x_next = slide.next_change_after(dt_1x_first, 1.0).unwrap();
        let dt_2x_next = slide.next_change_after(dt_2x_first, 2.0).unwrap();
        assert_eq!(dt_1x_next, Duration::from_millis(25));
        assert_eq!(dt_2x_next, Duration::from_micros(12_500));
    }

    #[test]
    fn loop_spec_unverified_candidate_falls_back_to_next_refresh() {
        // Review M2: a candidate the nudge cannot verify (here a whole period,
        // which lands back in the start bucket) must not read as "never
        // changes" while the endpoints sit in different buckets.
        let spec = LoopSpec::new(
            LoopWave::Cosine { from: 0.0, to: 1.0 },
            Duration::from_secs(1),
            PerceptualQuantum::Color8Bit,
        );
        let period_ns = spec.period.as_nanos();
        let quantum = spec.quantum.resolved(1.0);
        let k0 = bucket_f64(spec.sample_rem_f64(0, period_ns), quantum);
        assert_eq!(
            spec.earliest_crossing_from_dphases(&mut [1.0], 0, period_ns, quantum, k0),
            Some(Duration::from_nanos(1))
        );
        // No in-range candidate is still "no crossing" (sawtooth tail, wrap
        // handled by the caller).
        assert_eq!(
            spec.earliest_crossing_from_dphases(&mut [], 0, period_ns, quantum, k0),
            None
        );
        assert_eq!(
            spec.earliest_crossing_from_dphases(&mut [f64::NAN, 2.0], 0, period_ns, quantum, k0),
            None
        );
        // The real solver still places the exact crossing.
        let dt = spec.next_change_after(Duration::ZERO, 1.0).unwrap();
        assert!(dt > Duration::from_nanos(1));
    }

    #[test]
    fn motion_mode_stricter_ordering() {
        assert_eq!(
            MotionMode::Full.stricter(MotionMode::Full),
            MotionMode::Full
        );
        assert_eq!(
            MotionMode::Full.stricter(MotionMode::Calm),
            MotionMode::Calm
        );
        assert_eq!(
            MotionMode::Calm.stricter(MotionMode::Full),
            MotionMode::Calm
        );
        assert_eq!(MotionMode::Full.stricter(MotionMode::Off), MotionMode::Off);
        assert_eq!(MotionMode::Calm.stricter(MotionMode::Off), MotionMode::Off);
        assert_eq!(MotionMode::Off.stricter(MotionMode::Full), MotionMode::Off);
    }

    /// `n` live node ids.
    fn nodes(n: usize) -> Vec<NodeId> {
        let mut ids = crate::handle::Ids::<crate::node::Node>::new();
        (0..n).map(|_| ids.lease().expect("a free id")).collect()
    }

    const EASE: Duration = Duration::from_millis(600);

    /// A chassis-shaped retarget on channel 0: linear, 600 ms, from `0.0`
    /// when nothing runs there.
    fn retarget(table: &mut AnimTable, node: NodeId, to: f32) {
        table.stage_track(node, 0, Activity::Decorative, 0.0, to, EASE, Curve::Linear);
    }

    /// The value `(node, 0)` shows on the frame `prepare_props` just ran.
    fn shown(table: &AnimTable, node: NodeId) -> f32 {
        table.sample(node, 0, 1.0).expect("a one-shot").0
    }

    /// Review S1 under N3: every shot stamped in one frame shares its start,
    /// and loops share a due time or a paused rest. A burst of replaces or
    /// cancels rebuilds the caches at most once, at the next frame, and a
    /// removal that leaves a tie standing rebuilds nothing.
    #[test]
    fn tied_bursts_rebuild_the_caches_at_most_once() {
        let keys = nodes(1_000);
        let t0 = Instant::now();
        let frame = |k: u64| t0 + Duration::from_millis(8 * k);
        let mut table = AnimTable::new(2_000);
        for &n in &keys {
            retarget(&mut table, n, 1.0);
        }
        table.prepare_props(Some(frame(1)), 1.0, |_| {});
        assert_eq!(table.min_oneshot_ties, 1_000, "one frame, one start");
        let base = table.rebuilds;
        for &n in &keys {
            retarget(&mut table, n, 0.0); // 1,000 releases in one ingest
        }
        assert_eq!(table.rebuilds, base, "a replace never rebuilds");
        table.prepare_props(Some(frame(2)), 1.0, |_| {});
        assert_eq!(table.rebuilds, base + 1, "the frame rebuilds once");
        for &n in &keys[1..] {
            assert!(table.cancel(n, 0));
        }
        table.prepare_props(Some(frame(3)), 1.0, |_| {});
        assert_eq!(table.rebuilds, base + 1, "a standing tie rebuilds nothing");
        assert_eq!(table.min_oneshot_ties, 1);

        let mut loops = AnimTable::new(2_000);
        for &n in &keys {
            loops.register_ambient(n, 1, t0, None, None);
        }
        loops.prepare_props(Some(frame(1)), 1.0, |_| {});
        assert_eq!(loops.next_loop_due_ties, 1_000, "opaque loops share a due");
        let base = loops.rebuilds;
        for &n in &keys[500..] {
            assert!(loops.cancel(n, 1));
        }
        loops.prepare_props(Some(frame(2)), 1.0, |_| {});
        assert_eq!(loops.rebuilds, base, "a shared due keeps its tie");
        let _ = loops.set_motion_mode(MotionMode::Calm);
        loops.prepare_props(Some(frame(3)), 1.0, |_| {});
        loops.finish_props(Some(frame(3)), 1.0);
        assert_eq!(loops.paused_rest_written_count, 500, "every loop at rest");
        let base = loops.rebuilds;
        for &n in &keys[1..500] {
            assert!(loops.cancel(n, 1));
        }
        loops.prepare_props(Some(frame(4)), 1.0, |_| {});
        assert_eq!(loops.rebuilds, base, "a rest count needs no rebuild");
        assert_eq!(loops.paused_rest_written_count, 1);
    }

    /// Review F4/F5: a covered window asks for no frame, so its cancels and
    /// retargets run back to back. The records stay bounded, and the frame
    /// back stamps exactly the live shots.
    #[test]
    fn covered_cancel_and_retarget_never_piles_up_staged_records() {
        let keys = nodes(3);
        let mut table = AnimTable::new(16);
        let _ = table.set_occluded(true);
        for i in 0..10_000 {
            let n = keys[i % 3];
            if i >= 3 {
                assert!(table.cancel(n, 0));
            }
            retarget(&mut table, n, (i % 2) as f32);
            assert!(
                table.staged.len() <= 2 * table.pending_count + 65,
                "cycle {i}: {} records for {} staged shots",
                table.staged.len(),
                table.pending_count
            );
        }
        // One channel cancelled and retargeted: its record is the newest.
        for i in 0..1_000 {
            assert!(table.cancel(keys[2], 0));
            retarget(&mut table, keys[2], (i % 2) as f32);
        }
        assert!(table.staged.len() <= 2 * 3 + 65);
        let _ = table.set_occluded(false);
        let t = Instant::now();
        let mut marked = 0;
        table.prepare_props(Some(t), 1.0, |_| marked += 1);
        assert_eq!((table.len(), marked), (3, 3), "the three live shots run");
        assert!(table.staged.is_empty());
    }

    /// Staging's edges (Fable review): a shot cancelled, unmounted or
    /// registered over before its frame leaves nothing behind; a shot staged
    /// again after a cancel starts fresh (the slot check), not from the
    /// cancelled motion; a shot staged over a loop replaces it; a retarget of
    /// a delayed track starts from what that track shows, its `from`.
    #[test]
    fn staging_edges_cancel_unmount_restage_replace_and_delayed_seed() {
        let n = nodes(3);
        let (a, b, c) = (n[0], n[1], n[2]);
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(100);
        let lead = FIRST_FRAME_LEAD.as_secs_f32() / EASE.as_secs_f32();
        let mut table = AnimTable::new(16);
        let live = Track::new(0.0, 1.0, t0, EASE, Curve::Linear);
        table.register_track(a, 0, Activity::Decorative, live);
        retarget(&mut table, a, 0.0); // seeded by `live`
        retarget(&mut table, b, 1.0);
        assert!(table.cancel(a, 0));
        retarget(&mut table, a, 0.5); // again: a new record, no seed
        retarget(&mut table, c, 1.0);
        table.stage_track(c, 1, Activity::Decorative, 0.0, 1.0, EASE, Curve::Linear);
        assert_eq!(table.unmount(c), 2);
        table.prepare_props(Some(t1), 1.0, |_| {});
        assert_eq!(table.len(), 2, "c's shots left with it");
        assert!(
            (shown(&table, a) - 0.5 * lead).abs() < 1e-5,
            "a starts fresh"
        );
        assert!((shown(&table, b) - lead).abs() < 1e-5);

        let mut table = AnimTable::new(16);
        table.register_ambient(a, 0, t0, None, None);
        retarget(&mut table, a, 1.0);
        assert!(!table.has_ambient(), "the shot replaced the loop");
        retarget(&mut table, b, 1.0);
        let held = Track::new(0.25, 0.25, t0, EASE, Curve::Linear);
        table.register_track(b, 0, Activity::Decorative, held);
        assert_eq!(table.staged.len(), 1, "b's record went with its shot");
        let delayed = Track::new(0.3, 1.0, t1 + EASE, EASE, Curve::Linear);
        table.register_track(c, 0, Activity::Decorative, delayed);
        retarget(&mut table, c, 0.0);
        table.prepare_props(Some(t1), 1.0, |_| {});
        assert!((shown(&table, a) - lead).abs() < 1e-5);
        assert_eq!(shown(&table, b), 0.25, "the registered track wins");
        assert!((shown(&table, c) - 0.3 * (1.0 - lead)).abs() < 1e-5);

        // Orphans left with no staged shot clear at the next staging.
        let mut table = AnimTable::new(16);
        retarget(&mut table, a, 1.0);
        retarget(&mut table, b, 1.0);
        table.register_track(a, 0, Activity::Decorative, held);
        table.register_track(b, 0, Activity::Decorative, held);
        assert_eq!(table.staged.len(), 1, "a's record is an orphan");
        retarget(&mut table, c, 1.0);
        assert_eq!(table.staged.len(), 1, "the orphan cleared");
    }

    /// F-627 unit invariants: all-hidden one-shots need no frame pass; mixed
    /// hidden + shown marks and retires only the shown ones; hidden snapped
    /// `Pending` reports its exact target to `sample`/`is_settled`; on show,
    /// an ended or snapped hidden one-shot runs once and retires.
    #[test]
    fn hidden_oneshot_skips_frame_pass_prepare_and_finish_until_shown() {
        let n = nodes(3);
        let (hid, shown_node, staged_hid) = (n[0], n[1], n[2]);
        let t0 = Instant::now();
        let mut table = AnimTable::new(16);

        // Register a live track + spring on `hid`, then hide `hid`.
        table.register_track(
            hid,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t0, EASE, Curve::Linear),
        );
        table.register_spring(
            hid,
            1,
            Activity::Essential,
            Spring::new(0.0, 0.0, 50.0, t0, SpringConfig::SNAPPY),
        );
        assert!(table.update_hidden(|id| id == hid));
        assert!(!table.has_shown_oneshots());
        assert!(
            !table.needs_frame_pass(),
            "all hidden: skip lanes_with_anim"
        );
        assert!(!table.wants_frame(Some(t0 + Duration::from_millis(16))));
        assert_eq!(table.next_deadline(t0 + Duration::from_millis(16)), None);

        // Stage a hidden snapped shot: `needs_frame_pass` stays true for the
        // one stamp frame (stamping it with 0 `Props` marks while hidden), then
        // drops back to false so subsequent frames skip `lanes_with_anim` and
        // any FULL frame reads its exact target via the stamped `OneShot`.
        retarget(&mut table, staged_hid, 0.75);
        table.hide_new(staged_hid, 0);
        assert!(
            table.needs_frame_pass(),
            "one stamp pass owed for pending_count"
        );
        assert!(!table.wants_frame(Some(t0 + Duration::from_millis(16))));
        let mut stamped_marks = Vec::new();
        table.prepare_props(Some(t0 + Duration::from_millis(16)), 1.0, |id| {
            stamped_marks.push(id)
        });
        assert!(stamped_marks.is_empty(), "hidden staged shot marks 0 Props");
        table.finish_props(Some(t0 + Duration::from_millis(16)), 1.0);
        assert!(
            !table.needs_frame_pass(),
            "stamped hidden: skip lanes_with_anim"
        );
        assert_eq!(table.sample(staged_hid, 0, 1.0), Some((0.75, 0.0)));
        assert!(table.is_settled(staged_hid, 0, 1.0));

        // Add a shown one-shot: now `needs_frame_pass` is true, but `prepare_props`
        // marks ONLY `shown_node` and `finish_props` retires ONLY `shown_node`
        // even past `hid`'s end time (and even on an unsampled frame).
        table.register_track(
            shown_node,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t0, Duration::from_millis(100), Curve::Linear),
        );
        assert!(table.has_shown_oneshots());
        assert!(table.needs_frame_pass());
        let past_all = t0 + Duration::from_secs(10);
        let mut marked = Vec::new();
        table.prepare_props(Some(past_all), 1.0, |id| marked.push(id));
        assert_eq!(marked, vec![shown_node], "only the shown node runs Props");
        table.finish_props(Some(past_all), 1.0);
        assert_eq!(
            table.len(),
            3,
            "hidden shots stay unretired until shown delivers their final value"
        );
        assert!(!table.needs_frame_pass(), "only hidden shots remain");

        // Unsampled pass with a shown shot alongside hidden shots still spares
        // the hidden ones.
        table.register_track(
            shown_node,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t0, EASE, Curve::Linear),
        );
        marked.clear();
        table.prepare_props(None, 1.0, |id| marked.push(id));
        assert_eq!(marked, vec![shown_node]);
        table.finish_props(None, 1.0);
        assert_eq!(table.len(), 3, "hidden shots survive unsampled pass");

        // Show all hidden nodes: `needs_frame_pass` flips back on, one pass
        // marks all of them at their end values and retires them all.
        assert!(table.update_hidden(|_| false));
        assert!(table.needs_frame_pass());
        marked.clear();
        table.prepare_props(Some(past_all), 1.0, |id| marked.push(id));
        assert_eq!(marked.len(), 3);
        assert_eq!(table.sample(hid, 0, 1.0), Some((1.0, 0.0)));
        assert_eq!(table.sample(hid, 1, 1.0), Some((50.0, 0.0)));
        assert_eq!(table.sample(staged_hid, 0, 1.0), Some((0.75, 0.0)));
        table.finish_props(Some(past_all), 1.0);
        assert_eq!(table.len(), 0);
        assert!(!table.needs_frame_pass());
    }
}
