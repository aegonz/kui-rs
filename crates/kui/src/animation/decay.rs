use std::time::Duration;

use super::definition::{AnimationSpecError, duration_from_secs_ceil};

/// Validated exponential decay model:
/// `x(t) = (v0 / k) * (1 - exp(-k*t))`, `v(t) = v0 * exp(-k*t)`.
///
/// The animation slides from zero toward `v0 / friction` and
/// asymptotically settles. It is useful for fling-style inertial motion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecaySolver {
    friction: f64,
}

impl DecaySolver {
    /// Create a decay solver with a finite, strictly positive coefficient.
    pub fn new(friction: f64) -> Result<Self, AnimationSpecError> {
        if !friction.is_finite() {
            return Err(AnimationSpecError::NonFiniteParameter("decay friction"));
        }
        if friction <= 0.0 {
            return Err(AnimationSpecError::NonPositiveParameter("decay friction"));
        }
        Ok(Self { friction })
    }

    #[inline]
    pub(crate) const fn friction(self) -> f64 {
        self.friction
    }

    /// Resting offset reached as `t` approaches infinity for velocity `v0`.
    #[inline]
    pub fn target_offset(self, v0: f64) -> f64 {
        v0 / self.friction
    }

    /// Position at `t` seconds for initial velocity `v0`.
    #[inline]
    pub fn position(self, t: f64, v0: f64) -> f64 {
        let exponent = -self.friction * t;
        if exponent == 0.0 {
            return v0 * t;
        }
        if exponent.abs() < 0.5 {
            v0 * (t * (exponent.exp_m1() / exponent))
        } else {
            v0 * -exponent.exp_m1() / self.friction
        }
    }

    /// Velocity at `t` seconds for initial velocity `v0`.
    #[inline]
    pub fn velocity(self, t: f64, v0: f64) -> f64 {
        v0 * (-self.friction * t).exp()
    }

    /// Exact representable time at which `|v(t)| <= epsilon`.
    ///
    /// This applies no arbitrary duration floor or cap.
    pub fn settling_duration(self, v0: f64, epsilon: f64) -> Result<Duration, AnimationSpecError> {
        require_finite(v0, "decay initial velocity")?;
        require_positive(epsilon, "decay settle epsilon")?;
        if v0.abs() <= epsilon {
            return Ok(Duration::ZERO);
        }

        let speed = v0.abs();
        let relative_delta = (speed - epsilon) / epsilon;
        let logarithmic_ratio = if relative_delta.is_finite() {
            relative_delta.ln_1p()
        } else {
            speed.ln() - epsilon.ln()
        };
        let seconds = logarithmic_ratio / self.friction;
        let mut duration = duration_from_secs_ceil(seconds)?;
        loop {
            if self.velocity(duration.as_secs_f64(), v0).abs() <= epsilon {
                return Ok(duration);
            }
            duration = next_f64_sample_duration(duration)?;
        }
    }
}

fn next_f64_sample_duration(duration: Duration) -> Result<Duration, AnimationSpecError> {
    let one_nanosecond_later = duration
        .checked_add(Duration::from_nanos(1))
        .ok_or(AnimationSpecError::DurationOverflow)?;
    let sampled_seconds = duration.as_secs_f64();
    let next_sample = f64::from_bits(sampled_seconds.to_bits() + 1);
    Ok(one_nanosecond_later.max(duration_from_secs_ceil(next_sample)?))
}

fn require_finite(value: f64, parameter: &'static str) -> Result<(), AnimationSpecError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(AnimationSpecError::NonFiniteParameter(parameter))
    }
}

fn require_positive(value: f64, parameter: &'static str) -> Result<(), AnimationSpecError> {
    require_finite(value, parameter)?;
    if value <= 0.0 {
        Err(AnimationSpecError::NonPositiveParameter(parameter))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decay_rejects_non_positive_or_non_finite_friction() {
        assert!(DecaySolver::new(0.0).is_err());
        assert!(DecaySolver::new(-1.0).is_err());
        assert!(DecaySolver::new(f64::NAN).is_err());
        assert!(DecaySolver::new(f64::INFINITY).is_err());
    }

    #[test]
    fn decay_rejects_invalid_settle_inputs() {
        let solver = DecaySolver::new(1.0).unwrap();
        assert!(solver.settling_duration(f64::NAN, 0.01).is_err());
        assert!(solver.settling_duration(1.0, 0.0).is_err());
        assert!(solver.settling_duration(1.0, f64::INFINITY).is_err());
    }

    #[test]
    fn decay_settling_duration_is_not_clamped_to_thirty_seconds() {
        let duration = DecaySolver::new(0.1)
            .unwrap()
            .settling_duration(1.0, 0.01)
            .unwrap();
        assert!(duration > Duration::from_secs(30), "got {duration:?}");
    }

    #[test]
    fn decay_position_preserves_tiny_friction_progress() {
        let solver = DecaySolver::new(1e-20).unwrap();
        let position = solver.position(1.0, 2.0);
        assert!((position - 2.0).abs() < 1e-12, "got {position}");
    }

    #[test]
    fn decay_position_avoids_overflowing_intermediate_target() {
        let solver = DecaySolver::new(0.5).unwrap();
        let position = solver.position(1.0, f64::MAX);
        let expected = f64::MAX * (-(-0.5_f64).exp_m1() / 0.5);
        assert!(position.is_finite(), "got {position}");
        assert!((position - expected).abs() <= expected * 4.0 * f64::EPSILON);
    }

    #[test]
    fn positive_sub_nanosecond_decay_duration_rounds_up() {
        let solver = DecaySolver::new(1.0).unwrap();
        let epsilon = f64::from_bits(1.0_f64.to_bits() - 1);
        let duration = solver.settling_duration(1.0, epsilon).unwrap();
        assert_eq!(duration, Duration::from_nanos(1));
        assert!(solver.velocity(duration.as_secs_f64(), 1.0) <= epsilon);
    }

    #[test]
    fn extreme_finite_decay_ratio_uses_log_difference() {
        let solver = DecaySolver::new(1_000.0).unwrap();
        let duration = solver
            .settling_duration(f64::MAX, f64::MIN_POSITIVE)
            .unwrap();
        assert!((Duration::from_secs(1)..Duration::from_secs(2)).contains(&duration));
        assert!(
            solver.velocity(duration.as_secs_f64(), f64::MAX) <= f64::MIN_POSITIVE,
            "duration {duration:?} ended early"
        );
    }

    #[test]
    fn decay_settling_duration_advances_past_log_rounding_boundary() {
        let solver = DecaySolver::new(0.1).unwrap();
        let boundary_velocity = solver.velocity(1_000.0, 1.0);
        let epsilon = f64::from_bits(boundary_velocity.to_bits() - 1);
        let duration = solver.settling_duration(1.0, epsilon).unwrap();
        assert_eq!(duration, Duration::new(1_000, 1));
        assert!(
            solver.velocity(duration.as_secs_f64(), 1.0) <= epsilon,
            "duration {duration:?} still exceeds epsilon"
        );
    }

    #[test]
    fn decay_settling_duration_is_never_early_across_numeric_boundaries() {
        for friction in [0.1, 0.5, 1.0, std::f64::consts::PI, 100_000.0] {
            let solver = DecaySolver::new(friction).unwrap();
            for v0 in [1e-200, 1.0, 1e200] {
                for elapsed in [1e-9, 1e-3, 1.0, 1_000.0] {
                    let boundary_velocity = solver.velocity(elapsed, v0).abs();
                    if boundary_velocity == 0.0 || !boundary_velocity.is_finite() {
                        continue;
                    }
                    let epsilon = f64::from_bits(boundary_velocity.to_bits() - 1);
                    if epsilon == 0.0 {
                        continue;
                    }
                    let duration = solver.settling_duration(v0, epsilon).unwrap();
                    assert!(
                        solver.velocity(duration.as_secs_f64(), v0).abs() <= epsilon,
                        "friction {friction}, v0 {v0:e}, epsilon {epsilon:e}, duration {duration:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn adjacent_huge_decay_values_settle_without_cancellation_or_iteration() {
        const PROBE_ENV: &str = "KUI_ADJACENT_HUGE_DECAY_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            let friction = 1e-20;
            let solver = DecaySolver::new(friction).unwrap();
            for v0 in [1e200, 1e250, 1e300, f64::MAX / 2.0] {
                let epsilon = f64::from_bits(v0.to_bits() - 1);
                let relative_delta = (v0 - epsilon) / epsilon;
                let true_seconds = relative_delta.ln_1p() / friction;
                let expected_floor = duration_from_secs_ceil(true_seconds).unwrap();
                let duration = solver.settling_duration(v0, epsilon).unwrap();
                assert!(duration >= expected_floor);
                assert!(duration <= expected_floor + Duration::from_nanos(1));
                assert!(solver.velocity(duration.as_secs_f64(), v0) <= epsilon);
            }
            return;
        }

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::decay::tests::adjacent_huge_decay_values_settle_without_cancellation_or_iteration",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "adjacent decay probe failed: {status}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("adjacent decay probe did not terminate");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn already_settled_decay_has_zero_duration() {
        let duration = DecaySolver::new(1.0)
            .unwrap()
            .settling_duration(0.01, 0.01)
            .unwrap();
        assert_eq!(duration, Duration::ZERO);
    }

    #[test]
    fn decay_settles_toward_target_offset() {
        let solver = DecaySolver::new(2.0).unwrap();
        let target = solver.target_offset(10.0);
        assert!(target > 0.0);
        let position = solver.position(5.0, 10.0);
        assert!(
            position > 0.95 * target,
            "expected near {target}, got {position}"
        );
    }

    #[test]
    fn velocity_decays_to_zero() {
        let solver = DecaySolver::new(5.0).unwrap();
        let velocity = solver.velocity(2.0, 10.0);
        assert!(velocity.abs() < 0.01, "got {velocity}");
    }

    #[test]
    fn settling_duration_shrinks_with_friction() {
        let low = DecaySolver::new(1.0)
            .unwrap()
            .settling_duration(10.0, 0.05)
            .unwrap();
        let high = DecaySolver::new(5.0)
            .unwrap()
            .settling_duration(10.0, 0.05)
            .unwrap();
        assert!(low > high);
    }
}
