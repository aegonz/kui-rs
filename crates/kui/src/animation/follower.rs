//! Exponential follower: a value that eases toward a *moving* target under an
//! externally supplied clock.

use std::time::Duration;

use super::definition::AnimationSpecError;

/// A value that continuously eases toward a target that may change on every
/// step, advanced by an explicit time delta.
///
/// # Why this exists
///
/// Every other primitive in this module animates a *state transition*: a
/// [`Simulation`](super::Simulation) or [`Keyframes`](super::Keyframes) track
/// runs a fixed trajectory from a start value to a known target, driven by the
/// framework's own clock. Restarting one because the target moved resets its
/// elapsed time, so a target that moves every frame never makes progress.
///
/// A follower is the complement. It has no timeline and no end: it is told
/// where the target is *now* and how much time has passed, and closes part of
/// the remaining distance. That makes it the right primitive whenever the
/// animated quantity is **data rather than a state change** — a live gauge, a
/// smoothed scroll or hover indicator, a cursor trail, a value produced by a
/// simulation or by a playback clock that is not wall time.
///
/// # Model
///
/// A first-order exponential lag:
///
/// ```text
/// value += (target - value) * (1 - exp(-dt / tau))
/// ```
///
/// Three properties make this the safe default for chasing live data:
///
/// * **Frame-rate independent.** One 100 ms step and ten 10 ms steps land on
///   the same value, so the same `tau` reads identically at 60 Hz and 120 Hz.
/// * **Never overshoots.** The value is always a convex combination of itself
///   and the target, so it cannot ring or exceed the data — which matters when
///   the data is authoritative (a price, a progress fraction, a measurement).
/// * **Continuous under a jumping target.** No trajectory is restarted, so a
///   target that moves mid-flight bends the motion instead of snapping it.
///
/// `tau` is the time constant: one `tau` closes ~63 % of the remaining
/// distance, three close ~95 %.
///
/// # Settling
///
/// Exponential approach is asymptotic. Callers that need the follower to stop
/// exactly on the target — to end a paint loop, or to avoid sub-pixel churn —
/// give it a settle epsilon with [`Follower::with_settle_epsilon`]; once the
/// remaining distance falls at or below it, [`Follower::advance`] snaps and
/// [`Follower::is_settled_at`] reports `true`.
///
/// ```
/// # use std::time::Duration;
/// # use kui::animation::Follower;
/// let mut follower = Follower::starting_at(0.0, Duration::from_millis(80))
///     .unwrap()
///     .with_settle_epsilon(1e-3)
///     .unwrap();
/// // Chase a target that keeps moving.
/// for step in 0..10 {
///     follower.advance(f64::from(step), Duration::from_millis(16));
/// }
/// assert!(follower.value() > 0.0 && follower.value() < 9.0);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Follower {
    value: f64,
    time_constant_secs: f64,
    settle_epsilon: f64,
}

impl Follower {
    /// A follower resting at `0.0` with time constant `time_constant`.
    ///
    /// # Errors
    ///
    /// Returns an error when `time_constant` is zero. A zero time constant is
    /// not "instant" — it is a degenerate model — so callers that want a snap
    /// should call [`Follower::snap_to`] instead of encoding it as a rate.
    pub fn new(time_constant: Duration) -> Result<Self, AnimationSpecError> {
        Self::starting_at(0.0, time_constant)
    }

    /// A follower resting at `value` with time constant `time_constant`.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` is not finite or `time_constant` is zero.
    pub fn starting_at(value: f64, time_constant: Duration) -> Result<Self, AnimationSpecError> {
        if !value.is_finite() {
            return Err(AnimationSpecError::NonFiniteParameter("follower value"));
        }
        let time_constant_secs = validated_time_constant(time_constant)?;
        Ok(Self {
            value,
            time_constant_secs,
            settle_epsilon: 0.0,
        })
    }

    /// Set the distance at or below which the follower snaps onto its target.
    ///
    /// # Errors
    ///
    /// Returns an error when `epsilon` is negative or not finite.
    pub fn with_settle_epsilon(mut self, epsilon: f64) -> Result<Self, AnimationSpecError> {
        if !epsilon.is_finite() {
            return Err(AnimationSpecError::NonFiniteParameter(
                "follower settle epsilon",
            ));
        }
        if epsilon < 0.0 {
            return Err(AnimationSpecError::NonPositiveParameter(
                "follower settle epsilon",
            ));
        }
        self.settle_epsilon = epsilon;
        Ok(self)
    }

    /// The current value.
    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    /// The configured time constant, in seconds.
    #[must_use]
    pub const fn time_constant_secs(&self) -> f64 {
        self.time_constant_secs
    }

    /// Jump to `value` with no easing. Non-finite values are ignored.
    ///
    /// Use this across discontinuities the follower must not animate through —
    /// a new data series, a seek, a re-anchored coordinate space.
    pub fn snap_to(&mut self, value: f64) {
        if value.is_finite() {
            self.value = value;
        }
    }

    /// Replace the time constant, keeping the current value.
    ///
    /// # Errors
    ///
    /// Returns an error when `time_constant` is zero.
    pub fn set_time_constant(&mut self, time_constant: Duration) -> Result<(), AnimationSpecError> {
        self.time_constant_secs = validated_time_constant(time_constant)?;
        Ok(())
    }

    /// Close part of the distance to `target` over `dt` and return the new
    /// value.
    ///
    /// A non-finite `target` holds the current value: bad data must not be able
    /// to poison an animated field. A zero `dt` is a no-op, and a `dt` far
    /// larger than the time constant converges to an exact snap.
    pub fn advance(&mut self, target: f64, dt: Duration) -> f64 {
        if !target.is_finite() {
            return self.value;
        }
        let distance = target - self.value;
        if distance.abs() <= self.settle_epsilon {
            self.value = target;
            return self.value;
        }
        let dt_secs = dt.as_secs_f64();
        if dt_secs <= 0.0 {
            return self.value;
        }
        // `1 - exp(-x)` written as `-expm1(-x)`, which keeps full precision for
        // the small exponents that a 16 ms step against a 100 ms constant
        // produces every frame.
        let closed = -(-(dt_secs / self.time_constant_secs)).exp_m1();
        let next = self.value + distance * closed;
        self.value = if next.is_finite() { next } else { target };
        if (target - self.value).abs() <= self.settle_epsilon {
            self.value = target;
        }
        self.value
    }

    /// Whether the follower has arrived at `target` within its settle epsilon.
    #[must_use]
    pub fn is_settled_at(&self, target: f64) -> bool {
        (target - self.value).abs() <= self.settle_epsilon
    }
}

fn validated_time_constant(time_constant: Duration) -> Result<f64, AnimationSpecError> {
    let seconds = time_constant.as_secs_f64();
    if seconds <= 0.0 {
        return Err(AnimationSpecError::NonPositiveParameter(
            "follower time constant",
        ));
    }
    Ok(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_zero_time_constant_and_non_finite_start() {
        assert!(Follower::new(Duration::ZERO).is_err());
        assert!(Follower::starting_at(f64::NAN, Duration::from_millis(10)).is_err());
        assert!(Follower::starting_at(f64::INFINITY, Duration::from_millis(10)).is_err());
        let follower = Follower::new(Duration::from_millis(10)).unwrap();
        assert!(follower.with_settle_epsilon(-1.0).is_err());
        assert!(follower.with_settle_epsilon(f64::NAN).is_err());
    }

    #[test]
    fn one_time_constant_closes_the_documented_share_of_the_distance() {
        let mut follower = Follower::starting_at(0.0, Duration::from_millis(100)).unwrap();
        follower.advance(1.0, Duration::from_millis(100));
        // 1 - 1/e
        assert!(
            (follower.value() - 0.632_120_558).abs() < 1e-6,
            "got {}",
            follower.value()
        );
    }

    #[test]
    fn advancing_is_frame_rate_independent() {
        let tau = Duration::from_millis(80);
        let mut coarse = Follower::starting_at(0.0, tau).unwrap();
        coarse.advance(10.0, Duration::from_millis(100));

        let mut fine = Follower::starting_at(0.0, tau).unwrap();
        for _ in 0..10 {
            fine.advance(10.0, Duration::from_millis(10));
        }

        assert!(
            (coarse.value() - fine.value()).abs() < 1e-9,
            "coarse {} vs fine {}",
            coarse.value(),
            fine.value()
        );
    }

    #[test]
    fn never_overshoots_even_when_the_target_keeps_moving() {
        let mut follower = Follower::starting_at(0.0, Duration::from_millis(50)).unwrap();
        let mut target = 0.0;
        for _ in 0..200 {
            target += 0.5;
            let value = follower.advance(target, Duration::from_millis(16));
            assert!(
                value <= target,
                "follower {value} passed its rising target {target}"
            );
        }
        // A monotonically rising target keeps the follower strictly behind it.
        assert!(follower.value() < target);
        assert!(follower.value() > 0.0);
    }

    #[test]
    fn a_step_far_beyond_the_time_constant_converges_to_the_target() {
        let mut follower = Follower::starting_at(0.0, Duration::from_millis(10)).unwrap();
        follower.advance(5.0, Duration::from_secs(10));
        assert!((follower.value() - 5.0).abs() < 1e-12);
    }

    #[test]
    fn zero_elapsed_time_and_non_finite_targets_hold_the_value() {
        let mut follower = Follower::starting_at(3.0, Duration::from_millis(10)).unwrap();
        assert!((follower.advance(9.0, Duration::ZERO) - 3.0).abs() < f64::EPSILON);
        assert!((follower.advance(f64::NAN, Duration::from_millis(10)) - 3.0).abs() < f64::EPSILON);
        assert!(
            (follower.advance(f64::INFINITY, Duration::from_millis(10)) - 3.0).abs() < f64::EPSILON
        );
    }

    #[test]
    fn settle_epsilon_snaps_and_reports_arrival() {
        let mut follower = Follower::starting_at(0.0, Duration::from_millis(20))
            .unwrap()
            .with_settle_epsilon(1e-3)
            .unwrap();
        assert!(!follower.is_settled_at(1.0));
        for _ in 0..100 {
            follower.advance(1.0, Duration::from_millis(16));
        }
        assert!(follower.is_settled_at(1.0));
        assert!((follower.value() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn snap_to_ignores_non_finite_values() {
        let mut follower = Follower::starting_at(1.0, Duration::from_millis(10)).unwrap();
        follower.snap_to(7.5);
        assert!((follower.value() - 7.5).abs() < f64::EPSILON);
        follower.snap_to(f64::NAN);
        assert!((follower.value() - 7.5).abs() < f64::EPSILON);
    }

    #[test]
    fn the_time_constant_can_be_retuned_without_disturbing_the_value() {
        let mut follower = Follower::starting_at(2.0, Duration::from_millis(10)).unwrap();
        follower
            .set_time_constant(Duration::from_millis(40))
            .unwrap();
        assert!((follower.value() - 2.0).abs() < f64::EPSILON);
        assert!(
            (follower.time_constant_secs() - 0.04).abs() < 1e-12,
            "got {}",
            follower.time_constant_secs()
        );
        assert!(follower.set_time_constant(Duration::ZERO).is_err());
    }
}
