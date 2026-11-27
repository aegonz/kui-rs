//! Closed-form UI-sampled animations, activity classes, [`MotionMode`], and
//! ambient idle management (`S-anim`).
//!
//! All animation curves ([`Curve`], [`Track`], [`Spring`]) are closed-form and
//! sampled at the frame's planned `sample_time` — never `Instant::now()` — with
//! zero heap allocations on steady frames.
//!
//! - **One-shot transitions** ([`Track`] and [`Spring`]) settle in finite time
//!   (springs scale their settle threshold by `1.0 / scale`), emit one final
//!   `Props` pass with the exact end value, and remove themselves so an idle
//!   window produces zero frames.
//! - **Mid-flight retargeting** preserves continuity: `Track::retarget` starts
//!   from `old.sample(sample_time)` and `Spring::retarget` preserves both
//!   position and velocity at `sample_time`.
//! - **Activity classes** ([`Activity::Essential`], [`Activity::Decorative`],
//!   [`Activity::Ambient`]) combine with [`MotionMode`] (`Full`, `Calm`, `Off`)
//!   and a configurable ambient idle timeout (default 30 s, reset on
//!   non-synthetic user input) so an unattended window reaches zero wakes and
//!   zero frames.

#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use crate::node::NodeId;
use crate::paint::Painter;
use crate::phase::DemandClass;
use kui_records::PaletteEntry;

/// Default duration of user inactivity after which [`Activity::Ambient`]
/// animations pause at their rest state (30 s).
pub const DEFAULT_AMBIENT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Default minimum interval between [`Activity::Ambient`] samples (~30 fps,
/// matching `kui-frame`'s O1 ambient interval).
pub const DEFAULT_AMBIENT_CADENCE: Duration = Duration::from_nanos(33_333_333);

/// Safety ceiling on analytical spring settle time so even very lightly damped
/// springs settle in finite time and idle draws zero frames.
const SPRING_MAX_SETTLE_SECS: f64 = 10.0;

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
    #[must_use]
    pub fn is_settled(&self, at: Instant) -> bool {
        self.duration.is_zero() || self.from == self.to || at >= self.end()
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
    /// Spring stiffness `k` (in `1 / s^2` per unit mass).
    pub stiffness: f32,
    /// Viscous damping `c` (in `1 / s` per unit mass).
    pub damping: f32,
    /// Mass `m` (positive; clamped to `>= 1e-4`).
    pub mass: f32,
    /// Settle tolerance in device pixels (logical tolerance is
    /// `settle_px / scale.max(1.0)`).
    pub settle_px: f32,
}

impl SpringConfig {
    /// Snappy, critically damped UI spring (`stiffness = 380`, `damping = 39`).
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

    /// Analytical `(displacement, velocity)` relative to `target` at elapsed
    /// seconds `elapsed >= 0`, plus the monotonic decay envelope bound `>= |x(t)|`.
    fn eval_raw(&self, elapsed: f64) -> (f64, f64, f64) {
        let (stiffness, damping, mass, _) = self.config.sanitized();
        let x0 = f64::from(self.initial_pos) - f64::from(self.target);
        let v0 = f64::from(self.initial_vel);
        let wn = (stiffness / mass).sqrt();
        let zeta = damping / (2.0 * (stiffness * mass).sqrt());

        if (zeta - 1.0).abs() < 1e-6 {
            // Critically damped: x(t) = (x0 + (v0 + wn*x0)*t) * e^(-wn*t)
            let coeff_b = v0 + wn * x0;
            let exp_decay = (-wn * elapsed).exp();
            let disp = (x0 + coeff_b * elapsed) * exp_decay;
            let vel = (coeff_b - wn * (x0 + coeff_b * elapsed)) * exp_decay;
            let env = (x0.abs() + coeff_b.abs() * elapsed) * exp_decay;
            (disp, vel, env)
        } else if zeta < 1.0 {
            // Underdamped: x(t) = e^(-zeta*wn*t) * (A cos(wd*t) + B sin(wd*t))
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
            // Overdamped: x(t) = c1*e^(r1*t) + c2*e^(r2*t)
            let root_disc = (zeta * zeta - 1.0).sqrt();
            let r1 = -wn * (zeta - root_disc); // slower root (closer to 0)
            let r2 = -wn * (zeta + root_disc); // faster root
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

    /// Whether the spring has settled within `1 / scale` logical points at `at`.
    ///
    /// Uses the analytical decay envelope so an underdamped spring passing
    /// through `target` with high velocity never settles prematurely, while
    /// once settled it remains monotonically settled for all later instants.
    #[must_use]
    pub fn is_settled(&self, at: Instant, scale: f32) -> bool {
        let eps = f64::from(self.settle_threshold(scale));
        let (k, _, m, _) = self.config.sanitized();
        let wn = (k / m).sqrt();
        let vel_eps = eps * wn.max(1.0);
        let x0 = f64::from(self.initial_pos) - f64::from(self.target);
        let v0 = f64::from(self.initial_vel);
        if x0.abs() <= eps && v0.abs() <= vel_eps {
            return true;
        }
        let Some(elapsed) = at.checked_duration_since(self.start) else {
            return false;
        };
        let t = elapsed.as_secs_f64();
        if t >= SPRING_MAX_SETTLE_SECS {
            return true;
        }
        let (_, v, env) = self.eval_raw(t);
        env <= eps && v.abs() <= vel_eps
    }

    /// Sample `(position, velocity)` in logical points at planned time `at` and
    /// device scale `scale`. Returns exact `(target, 0.0)` once settled.
    #[must_use]
    pub fn sample(&self, at: Instant, scale: f32) -> (f32, f32) {
        if self.is_settled(at, scale) {
            return (self.target, 0.0);
        }
        let Some(elapsed) = at.checked_duration_since(self.start) else {
            return (self.initial_pos, self.initial_vel);
        };
        let (dx, v, _) = self.eval_raw(elapsed.as_secs_f64());
        ((f64::from(self.target) + dx) as f32, v as f32)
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

/// Activity class of an animation registration in `kui-core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Activity {
    /// Looping ambient animation (pulse, caret blink, drift): rate-capped to
    /// [`DEFAULT_AMBIENT_CADENCE`], suppressed under [`MotionMode::Calm`] and
    /// [`MotionMode::Off`], and paused after the ambient idle timeout.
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

impl Activity {
    pub(crate) const fn demand_class(self) -> DemandClass {
        match self {
            Self::Ambient => DemandClass::Ambient,
            Self::Decorative => DemandClass::Decorative,
            Self::Essential => DemandClass::Essential,
        }
    }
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
}

#[derive(Debug, Clone, Copy)]
enum AnimKind {
    OneShot {
        value: AnimValue,
        /// `true` once the animation's exact end value has been written by a
        /// `Props` pass at or after settle.
        final_written: bool,
    },
    Ambient {
        phase_origin: Instant,
        /// `true` once the rest state has been delivered by `Props` after
        /// pausing (so paused ambient demands zero frames).
        paused_rest_written: bool,
        /// `true` for the first frame after registration or resume so the node
        /// always runs once immediately.
        needs_initial: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct AnimEntry {
    node: NodeId,
    channel: u16,
    activity: Activity,
    kind: AnimKind,
}

/// One nominal 120 Hz refresh period (`8_333_333 ns`) subtracted when anchoring
/// an unstamped palette fade on its first sampled frame so the very first
/// sampled frame already shows real progress (`w-design` ruling 9 / `AC1`).
pub(crate) const PALETTE_FADE_LEAD: Duration = Duration::from_nanos(8_333_333);

/// Header for one active, disjoint palette-range cross-fade `[first, end)`
/// (`Activity::Decorative`). Endpoint premultiplied colors live at indices
/// `[first..end]` in [`PaletteFades::from`] and [`PaletteFades::to`].
#[derive(Debug, Clone, Copy)]
struct PaletteFadeHeader {
    first: u16,
    end: u32,
    /// Anchored start instant (`t - PALETTE_FADE_LEAD` on the first sampled
    /// frame that steps this fade, so idle windows never snap on wakeup and
    /// frame 1 already shows progress).
    start: Option<Instant>,
    duration: Duration,
    curve: Curve,
}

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
    /// Pre-reserved header capacity covering all 33 theme blocks plus splits.
    const INITIAL_HEADERS: usize = 40;
    /// Pre-reserved slot mirror matching `APP_SLOTS` (512 slots = 8 KiB/vec).
    const INITIAL_SLOTS: usize = 512;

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
                .get_or_insert_with(|| t.checked_sub(PALETTE_FADE_LEAD).unwrap_or(t));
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

/// Per-window animation table owned by [`crate::phase::Tree`].
///
/// Pre-reserved so steady-frame registration, sampling, retargeting, and
/// unmount cleanup allocate zero heap blocks.
#[derive(Debug)]
pub(crate) struct AnimTable {
    entries: Vec<AnimEntry>,
    ambient_count: usize,
    motion_mode: MotionMode,
    ambient_idle_timeout: Duration,
    ambient_cadence: Duration,
    last_user_input: Option<Instant>,
    ambient_last_fire: Option<Instant>,
    /// Whether ambient loops are admitted during the currently running `Props`
    /// pass.
    ambient_active_this_frame: bool,
    /// Planned sample time of the currently running `Props` pass, if any.
    current_sample_time: Option<Instant>,
    /// Sample time staged by `Phases::frame_sampled` for `lanes_with_anim`.
    pending_sample_time: Option<Instant>,
    /// Most recent planned sample time passed to [`crate::phase::Phases::frame_sampled`].
    last_sample_time: Option<Instant>,
    /// Cold lazily-allocated table of active palette-range cross-fades.
    palette_fades: Option<Box<PaletteFades>>,
    /// Whether `palette_fades` holds an active fade: kept inline so a frame
    /// with no fade reads one byte, never the Box (`WT2` train fix: the Box
    /// deref on every animated frame cost `release_ease_1k` +31 instructions).
    /// Every path that edits `palette_fades.active` updates it.
    palette_active: bool,
}

impl AnimTable {
    const INITIAL_CAP: usize = 64;

    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(Self::INITIAL_CAP),
            ambient_count: 0,
            motion_mode: MotionMode::Full,
            ambient_idle_timeout: DEFAULT_AMBIENT_IDLE_TIMEOUT,
            ambient_cadence: DEFAULT_AMBIENT_CADENCE,
            last_user_input: None,
            ambient_last_fire: None,
            ambient_active_this_frame: false,
            current_sample_time: None,
            pending_sample_time: None,
            last_sample_time: None,
            palette_fades: None,
            palette_active: false,
        }
    }

    pub(crate) const fn current_sample_time(&self) -> Option<Instant> {
        self.current_sample_time
    }

    pub(crate) const fn pending_sample_time(&self) -> Option<Instant> {
        self.pending_sample_time
    }

    pub(crate) const fn set_pending_sample_time(&mut self, t: Option<Instant>) {
        self.pending_sample_time = t;
    }

    pub(crate) const fn last_sample_time(&self) -> Option<Instant> {
        self.last_sample_time
    }

    pub(crate) const fn set_last_sample_time(&mut self, t: Instant) {
        self.last_sample_time = Some(t);
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.entries.is_empty() && !self.palette_active
    }

    pub(crate) const fn has_ambient(&self) -> bool {
        self.ambient_count > 0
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

    pub(crate) const fn ambient_idle_timeout(&self) -> Duration {
        self.ambient_idle_timeout
    }

    pub(crate) const fn ambient_cadence(&self) -> Duration {
        self.ambient_cadence
    }

    pub(crate) const fn last_user_input(&self) -> Option<Instant> {
        self.last_user_input
    }

    pub(crate) const fn set_ambient_idle_timeout(&mut self, timeout: Duration) {
        self.ambient_idle_timeout = timeout;
    }

    pub(crate) const fn set_ambient_cadence(&mut self, cadence: Duration) {
        self.ambient_cadence = cadence;
    }

    /// Change the window's [`MotionMode`].
    ///
    /// - Entering [`MotionMode::Off`] snaps all live one-shot animations to
    ///   their exact target end values so the next frame writes the final
    ///   value once and settles to zero frames, and marks active ambient
    ///   animations to write their rest state once.
    /// - Entering [`MotionMode::Calm`] pauses ambient animations (marking them
    ///   to write their rest state once) while letting one-shots finish.
    /// - Entering [`MotionMode::Full`] clears paused flags on ambient entries
    ///   so they resume cleanly on the next admitted frame.
    pub(crate) fn set_motion_mode(&mut self, mode: MotionMode) -> bool {
        if self.motion_mode == mode {
            return false;
        }
        self.motion_mode = mode;
        for entry in &mut self.entries {
            match &mut entry.kind {
                AnimKind::OneShot {
                    value,
                    final_written,
                } => {
                    if mode == MotionMode::Off {
                        value.snap();
                        *final_written = false;
                    }
                }
                AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    ..
                } => {
                    if mode == MotionMode::Full {
                        *paused_rest_written = false;
                        *needs_initial = true;
                    } else {
                        // Needs one frame to write rest state if it wasn't already paused.
                        *needs_initial = false;
                    }
                }
            }
        }
        true
    }

    /// Record non-synthetic user input at `now`, resetting the ambient idle
    /// timer and waking any idle-paused ambient animations under
    /// [`MotionMode::Full`].
    pub(crate) fn note_user_input(&mut self, now: Instant) {
        self.last_user_input = Some(match self.last_user_input {
            Some(prev) if prev > now => prev,
            _ => now,
        });
        if self.motion_mode == MotionMode::Full {
            for entry in &mut self.entries {
                if let AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    ..
                } = &mut entry.kind
                    && *paused_rest_written
                {
                    *paused_rest_written = false;
                    *needs_initial = true;
                }
            }
        }
    }

    /// Whether ambient motion is currently paused at `at` (due to
    /// [`MotionMode::Calm`]/[`MotionMode::Off`] or the ambient idle timeout).
    pub(crate) fn is_ambient_paused(&self, at: Option<Instant>) -> bool {
        if self.motion_mode != MotionMode::Full {
            return true;
        }
        let (Some(now), Some(last)) = (at, self.last_user_input) else {
            return false;
        };
        now.saturating_duration_since(last) >= self.ambient_idle_timeout
    }

    fn find(&self, node: NodeId, channel: u16) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.node == node && e.channel == channel)
    }

    fn upsert(&mut self, entry: AnimEntry) {
        let is_ambient = matches!(entry.kind, AnimKind::Ambient { .. });
        if let Some(idx) = self.find(entry.node, entry.channel) {
            let was_ambient = matches!(self.entries[idx].kind, AnimKind::Ambient { .. });
            self.entries[idx] = entry;
            if was_ambient && !is_ambient {
                self.ambient_count -= 1;
            } else if !was_ambient && is_ambient {
                self.ambient_count += 1;
            }
        } else {
            self.entries.push(entry);
            if is_ambient {
                self.ambient_count += 1;
            }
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
    ) {
        if self.motion_mode == MotionMode::Off {
            track.snap();
        }
        self.upsert(AnimEntry {
            node,
            channel,
            activity,
            kind: AnimKind::OneShot {
                value: AnimValue::Track(track),
                final_written: false,
            },
        });
    }

    /// Retarget `(node, channel)` to `to` starting at `at`, sampling the live
    /// track at `at` (`from = old.sample(at)`) or falling back to
    /// `fallback_from` when no track is active on that channel.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn retarget_track(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        fallback_from: f32,
        to: f32,
        at: Instant,
        duration: Duration,
        curve: Curve,
        scale: f32,
    ) {
        let from = self
            .find(node, channel)
            .and_then(|idx| match &self.entries[idx].kind {
                AnimKind::OneShot { value, .. } => Some(value.sample(at, scale).0),
                AnimKind::Ambient { .. } => None,
            })
            .unwrap_or(fallback_from);
        let track = Track::new(from, to, at, duration, curve);
        self.register_track(node, channel, activity, track);
    }

    /// Register an analytical [`Spring`] on `(node, channel)`.
    pub(crate) fn register_spring(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        mut spring: Spring,
    ) {
        if self.motion_mode == MotionMode::Off {
            spring.snap();
        }
        self.upsert(AnimEntry {
            node,
            channel,
            activity,
            kind: AnimKind::OneShot {
                value: AnimValue::Spring(spring),
                final_written: false,
            },
        });
    }

    /// Retarget `(node, channel)` to `to` at `at`, preserving both position and
    /// velocity of any live spring on that channel.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn retarget_spring(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        fallback_pos: f32,
        to: f32,
        at: Instant,
        config: SpringConfig,
        scale: f32,
    ) {
        let (pos, vel) = self
            .find(node, channel)
            .and_then(|idx| match &self.entries[idx].kind {
                AnimKind::OneShot { value, .. } => Some(value.sample(at, scale)),
                AnimKind::Ambient { .. } => None,
            })
            .unwrap_or((fallback_pos, 0.0));
        let spring = Spring::new(pos, vel, to, at, config);
        self.register_spring(node, channel, activity, spring);
    }

    /// Register a looping [`Activity::Ambient`] animation on `(node, channel)`
    /// anchored at `phase_origin`, seeding idle tracking from
    /// `last_user_activity` (or `phase_origin` when no user input has occurred).
    pub(crate) fn register_ambient(
        &mut self,
        node: NodeId,
        channel: u16,
        phase_origin: Instant,
        last_user_activity: Option<Instant>,
    ) {
        if let Some(activity) = last_user_activity {
            self.last_user_input = Some(match self.last_user_input {
                Some(prev) if prev > activity => prev,
                _ => activity,
            });
        } else if self.last_user_input.is_none() {
            self.last_user_input = Some(phase_origin);
        }
        self.upsert(AnimEntry {
            node,
            channel,
            activity: Activity::Ambient,
            kind: AnimKind::Ambient {
                phase_origin,
                paused_rest_written: false,
                needs_initial: true,
            },
        });
    }

    /// Cancel a single `(node, channel)` registration. Returns `true` if one
    /// was removed.
    pub(crate) fn cancel(&mut self, node: NodeId, channel: u16) -> bool {
        if let Some(idx) = self.find(node, channel) {
            let removed = self.entries.swap_remove(idx);
            if matches!(removed.kind, AnimKind::Ambient { .. }) {
                self.ambient_count -= 1;
            }
            true
        } else {
            false
        }
    }

    /// Unmount hook: immediately drop every one-shot and ambient registration
    /// owned by `node` (zero heap allocations).
    pub(crate) fn unmount(&mut self, node: NodeId) -> usize {
        let mut removed = 0;
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].node == node {
                let entry = self.entries.swap_remove(i);
                if matches!(entry.kind, AnimKind::Ambient { .. }) {
                    self.ambient_count -= 1;
                }
                removed += 1;
            } else {
                i += 1;
            }
        }
        removed
    }

    /// Whether any registered animation wants a frame at `at`.
    pub(crate) fn wants_frame(&self, at: Option<Instant>) -> bool {
        // The palette flag is read last: an active entry answers first.
        if self.entries.is_empty() {
            return self.palette_active;
        }
        let ambient_paused = self.is_ambient_paused(at);
        for entry in &self.entries {
            match entry.kind {
                AnimKind::OneShot { final_written, .. } => {
                    if !final_written {
                        return true;
                    }
                }
                AnimKind::Ambient {
                    paused_rest_written,
                    ..
                } => {
                    if !ambient_paused || !paused_rest_written {
                        return true;
                    }
                }
            }
        }
        self.palette_active
    }

    /// Highest [`DemandClass`] demanded by currently active animations at `at`.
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
        let ambient_paused = self.is_ambient_paused(at);
        for entry in &self.entries {
            let active = match entry.kind {
                AnimKind::OneShot { final_written, .. } => !final_written,
                AnimKind::Ambient {
                    paused_rest_written,
                    ..
                } => !ambient_paused || !paused_rest_written,
            };
            if active {
                class = class.max(entry.activity.demand_class());
            }
        }
        palette(class)
    }

    /// Next instant at which an animation needs a frame, given current time
    /// `now`:
    /// - `Some(now)` if any one-shot or palette cross-fade is active, or an
    ///   ambient entry owes an immediate initial or paused-rest frame;
    /// - `Some(last + cadence)` when only rate-capped ambient animations are
    ///   waiting for their next admitted slot;
    /// - `None` when idle (all one-shots settled, all ambient entries paused
    ///   and at rest, or no entries registered).
    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        // Every entry's due instant is at least `now`, so an active palette
        // fade's `Some(now)` is the earliest: read it after the loop.
        if self.entries.is_empty() {
            return self.palette_active.then_some(now);
        }
        let ambient_paused = self.is_ambient_paused(Some(now));
        let mut earliest: Option<Instant> = None;
        for entry in &self.entries {
            let due = match entry.kind {
                AnimKind::OneShot { final_written, .. } => (!final_written).then_some(now),
                AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    ..
                } => {
                    if ambient_paused {
                        (!paused_rest_written).then_some(now)
                    } else if needs_initial {
                        Some(now)
                    } else {
                        match self.ambient_last_fire {
                            None => Some(now),
                            Some(last) => {
                                let next = last.checked_add(self.ambient_cadence).unwrap_or(now);
                                Some(next.max(now))
                            }
                        }
                    }
                }
            };
            if let Some(d) = due {
                earliest = Some(match earliest {
                    Some(e) => e.min(d),
                    None => d,
                });
            }
        }
        if self.palette_active {
            return Some(now);
        }
        earliest
    }

    /// Prepare active animations before the `PROPS` pass of a frame sampled at
    /// `sample_time`, invoking `mark_props(node)` for each node whose `Props`
    /// lane must run this frame.
    pub(crate) fn prepare_props(
        &mut self,
        sample_time: Option<Instant>,
        mut mark_props: impl FnMut(NodeId),
    ) {
        self.current_sample_time = sample_time;
        if self.entries.is_empty() {
            self.ambient_active_this_frame = false;
            return;
        }
        if let Some(t) = sample_time
            && self.last_user_input.is_none()
        {
            self.last_user_input = Some(t);
        }
        let ambient_paused = self.is_ambient_paused(sample_time);
        let ambient_due = !ambient_paused
            && match (sample_time, self.ambient_last_fire) {
                (Some(now), Some(last)) => {
                    now.saturating_duration_since(last) >= self.ambient_cadence
                }
                (Some(_), None) => true,
                (None, _) => false,
            };
        let mut any_ambient_fired = false;
        self.ambient_active_this_frame = !ambient_paused;

        for entry in &mut self.entries {
            match &mut entry.kind {
                AnimKind::OneShot { final_written, .. } => {
                    if !*final_written {
                        mark_props(entry.node);
                    }
                }
                AnimKind::Ambient {
                    paused_rest_written,
                    needs_initial,
                    ..
                } => {
                    if ambient_paused {
                        if !*paused_rest_written {
                            mark_props(entry.node);
                        }
                    } else if ambient_due || *needs_initial {
                        mark_props(entry.node);
                        *needs_initial = false;
                        any_ambient_fired = true;
                    }
                }
            }
        }
        if any_ambient_fired && let Some(t) = sample_time {
            self.ambient_last_fire = Some(t);
        }
    }

    /// Retire settled one-shot animations and mark paused ambient rest writes
    /// complete after the `PROPS` pass finishes.
    pub(crate) fn finish_props(&mut self, sample_time: Option<Instant>, scale: f32) {
        if self.entries.is_empty() {
            self.current_sample_time = None;
            return;
        }
        let ambient_paused = self.is_ambient_paused(sample_time);
        let mut i = 0;
        while i < self.entries.len() {
            let remove = match &mut self.entries[i].kind {
                AnimKind::OneShot {
                    value,
                    final_written,
                } => {
                    let settled = match sample_time {
                        Some(t) => value.is_settled(t, scale),
                        // Unsampled `Phases::frame()` samples one-shots at their exact end
                        // values (`sample` / `is_settled`), so retire them in the same pass
                        // instead of wedging `wants_frame()`.
                        None => true,
                    };
                    if settled {
                        *final_written = true;
                        true
                    } else {
                        false
                    }
                }
                AnimKind::Ambient {
                    paused_rest_written,
                    ..
                } => {
                    if ambient_paused {
                        *paused_rest_written = true;
                    }
                    false
                }
            };
            if remove {
                self.entries.swap_remove(i);
            } else {
                i += 1;
            }
        }
        self.current_sample_time = None;
        debug_assert_eq!(
            self.ambient_count,
            self.entries
                .iter()
                .filter(|e| matches!(e.kind, AnimKind::Ambient { .. }))
                .count(),
            "AnimTable::ambient_count drifted"
        );
    }

    /// Sample `(value, velocity)` for `(node, channel)` at the current frame's
    /// planned `sample_time` and `scale`.
    #[must_use]
    pub(crate) fn sample(&self, node: NodeId, channel: u16, scale: f32) -> Option<(f32, f32)> {
        let idx = self.find(node, channel)?;
        match &self.entries[idx].kind {
            AnimKind::OneShot { value, .. } => match self.current_sample_time {
                Some(t) => Some(value.sample(t, scale)),
                None => Some((value.target(), 0.0)),
            },
            AnimKind::Ambient { .. } => None,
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
            AnimKind::OneShot { value, .. } => self
                .current_sample_time
                .is_none_or(|t| value.is_settled(t, scale)),
            AnimKind::Ambient { .. } => false,
        }
    }

    /// Elapsed duration since `phase_origin` for an active ambient loop on
    /// `(node, channel)`, or `None` when the ambient loop is paused (caller
    /// must emit its rest state) or absent.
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
            AnimKind::OneShot { .. } => None,
        }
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
        // EaseInOut is symmetric around (0.5, 0.5).
        assert!((Curve::EaseInOut.sample(0.5) - 0.5).abs() < 1e-4);
        // EaseOut starts faster than linear: sample(0.5) > 0.5.
        assert!(Curve::EaseOut.sample(0.5) > 0.65);
        // Overshoot bezier supports y outside [0, 1].
        let overshoot = Curve::CubicBezier([0.34, 1.56, 0.64, 1.0]);
        assert!(overshoot.sample(0.7) > 1.0);
    }

    #[test]
    fn track_sampling_settle_and_retarget_continuity() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(200);
        let mut tr = Track::new(10.0, 110.0, t0, dur, Curve::EaseOut);
        assert_eq!(tr.sample(t0), 10.0);
        assert!(!tr.is_settled(t0));
        let mid_t = t0 + Duration::from_millis(80);
        let mid_val = tr.sample(mid_t);
        assert!(mid_val > 10.0 && mid_val < 110.0);

        // Retarget rule: from = old.sample(mid_t), C0 continuous!
        tr.retarget(0.0, mid_t, Duration::from_millis(160), Curve::EaseInOut);
        assert_eq!(tr.from(), mid_val);
        assert_eq!(tr.sample(mid_t), mid_val);
        assert!(!tr.is_settled(mid_t + Duration::from_millis(159)));
        assert!(tr.is_settled(mid_t + Duration::from_millis(160)));
        assert_eq!(tr.sample(mid_t + Duration::from_millis(160)), 0.0);
        assert_eq!(tr.sample(mid_t + Duration::from_millis(500)), 0.0);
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
            // Must settle in finite time and stay settled monotonically.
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

        // Retarget preserves both position and velocity (C1 continuity).
        let mut s = Spring::new(0.0, 0.0, 100.0, t0, SpringConfig::SNAPPY);
        let mid = t0 + Duration::from_millis(40);
        let (p_before, v_before) = s.sample(mid, 2.0);
        assert!(v_before > 10.0, "moving toward 100: v={v_before}");
        s.retarget(0.0, mid, 2.0);
        let (p_after, v_after) = s.sample(mid, 2.0);
        assert!((p_after - p_before).abs() < 1e-4);
        assert!((v_after - v_before).abs() < 1e-4);
    }
}
