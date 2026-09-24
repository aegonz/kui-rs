//! Curve + duration tween over an explicit `[begin, end]` range.

use std::time::Duration;

use super::{Simulation, SimulationSample};
use crate::animation::Curve;

/// Drives a value from `begin` to `end` over a fixed `Duration`, shaped
/// by a [`Curve`].
///
/// The default `Simulation` for explicit transitions (size morphs,
/// opacity fades, anything with a clear start, end, and timing). The
/// output range is absolute — Flutter's `_InterpolationSimulation`
/// shape, not a `[0, 1]` progress. This is what
/// [`AnimationController::animate_to`](crate::animation::AnimationController::animate_to)
/// constructs internally.
///
/// `sample(0).value == begin`; terminal samples return `end` exactly.
/// Velocity is `(end - begin) * curve_velocity / duration_seconds`, so
/// hand-off into a follow-up simulation reads in consistent units.
///
/// A zero-duration `TweenSimulation` snaps immediately: its time-zero
/// sample contains `end`, is finished, and has zero velocity. The
/// controller treats that as the "no animation" path.
#[derive(Debug, Clone)]
pub struct TweenSimulation {
    begin: f64,
    end: f64,
    duration: Duration,
    curve: Curve,
}

impl TweenSimulation {
    /// Construct a tween simulation from `begin` to `end` over
    /// `duration`. `duration == Duration::ZERO` produces an immediate
    /// snap to `end`.
    ///
    /// # Panics
    ///
    /// Panics when either endpoint is non-finite.
    #[inline]
    #[must_use]
    pub fn new(begin: f64, end: f64, duration: Duration, curve: Curve) -> Self {
        assert!(
            begin.is_finite() && end.is_finite(),
            "TweenSimulation endpoints must be finite"
        );
        Self {
            begin,
            end,
            duration,
            curve,
        }
    }

    /// Convenience for a `0 → 1` progress tween. Equivalent to
    /// `TweenSimulation::new(0.0, 1.0, duration, curve)`.
    #[inline]
    #[must_use]
    pub fn unit(duration: Duration, curve: Curve) -> Self {
        Self::new(0.0, 1.0, duration, curve)
    }

    /// Starting value (`x(0)`).
    #[inline]
    #[must_use]
    pub const fn begin(&self) -> f64 {
        self.begin
    }

    /// Terminal value (`x(>= duration)`).
    #[inline]
    #[must_use]
    pub const fn end(&self) -> f64 {
        self.end
    }

    /// Total duration this simulation will animate for.
    #[inline]
    #[must_use]
    pub const fn duration(&self) -> Duration {
        self.duration
    }

    /// Configured curve.
    #[inline]
    #[must_use]
    pub fn curve(&self) -> Curve {
        self.curve.clone()
    }
}

impl Simulation for TweenSimulation {
    fn sample(&self, t: Duration) -> SimulationSample {
        if self.duration.is_zero() {
            return SimulationSample {
                value: self.end,
                velocity: 0.0,
                finished: true,
            };
        }
        let finished = t >= self.duration;
        let progress = if finished {
            1.0
        } else {
            (t.as_secs_f64() / self.duration.as_secs_f64()).clamp(0.0, 1.0)
        };
        let curved = self.curve.sample(progress);
        let derivative = self.curve.velocity(progress);
        SimulationSample {
            value: if finished {
                self.end
            } else {
                interpolate(self.begin, self.end, curved)
            },
            velocity: scale_difference(
                self.begin,
                self.end,
                derivative,
                self.duration.as_secs_f64(),
            ),
            finished,
        }
    }
}

fn interpolate(begin: f64, end: f64, progress: f64) -> f64 {
    let via_delta = begin + (end - begin) * progress;
    if via_delta.is_finite() {
        return via_delta;
    }
    let weighted = begin * (1.0 - progress) + end * progress;
    if weighted.is_finite() {
        return weighted;
    }
    let scale = begin.abs().max(end.abs());
    let delta = end - begin;
    let scaled_delta = if delta.is_finite() {
        delta / scale
    } else {
        end / scale - begin / scale
    };
    scaled_delta.mul_add(progress, begin / scale) * scale
}

fn scale_difference(begin: f64, end: f64, multiplier: f64, divisor: f64) -> f64 {
    if begin == end || multiplier == 0.0 {
        return 0.0;
    }
    let delta = end - begin;
    if delta.is_finite() {
        multiply_divide(delta, multiplier, divisor)
    } else {
        multiply_divide(end, multiplier, divisor) - multiply_divide(begin, multiplier, divisor)
    }
}

fn multiply_divide(value: f64, multiplier: f64, divisor: f64) -> f64 {
    if value == 0.0 || multiplier == 0.0 {
        return value * multiplier;
    }
    let product_first = value * multiplier / divisor;
    if product_first.is_finite() && product_first != 0.0 {
        return product_first;
    }
    let value_first = value / divisor * multiplier;
    if value_first.is_finite() && value_first != 0.0 {
        return value_first;
    }
    let multiplier_first = value * (multiplier / divisor);
    if multiplier_first.is_finite() && multiplier_first != 0.0 {
        multiplier_first
    } else {
        product_first
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::CubicBezier;

    #[test]
    fn tween_returns_coherent_value_velocity_and_finished() {
        let sim = TweenSimulation::new(10.0, 30.0, Duration::from_secs(2), Curve::Linear);

        let sample = sim.sample(Duration::from_secs(1));

        assert_eq!(sample.value, 20.0);
        assert!((sample.velocity - 10.0).abs() < 1e-9);
        assert!(!sample.finished);
    }

    #[test]
    fn tween_returns_exact_terminal_value() {
        let sim = TweenSimulation::new(
            -17.25,
            9.125,
            Duration::from_millis(333),
            Curve::EaseOutBack,
        );

        let sample = sim.sample(Duration::from_secs(10));

        assert_eq!(sample.value, 9.125);
        assert!(sample.finished);
    }

    #[test]
    fn tween_extreme_range_midpoint_avoids_intermediate_overflow() {
        let sim = TweenSimulation::new(-f64::MAX, f64::MAX, Duration::from_secs(2), Curve::Linear);

        let sample = sim.sample(Duration::from_secs(1));

        assert_eq!(sample.value, 0.0);
        assert_eq!(sample.velocity, f64::MAX);
        assert!(!sample.finished);
    }

    #[test]
    fn tween_preserves_finite_cubic_derivative_beyond_f32_range() {
        let curve = Curve::cubic_bezier(CubicBezier::new(0.25, f32::MAX, 0.75, -f32::MAX).unwrap());
        let sim = TweenSimulation::unit(Duration::from_secs(1), curve);

        let sample = sim.sample(Duration::from_millis(500));

        assert!(sample.value.is_finite(), "got {sample:?}");
        assert!(sample.velocity.is_finite(), "got {sample:?}");
        assert!(
            sample.velocity < -f64::from(f32::MAX),
            "derivative narrowed: {sample:?}"
        );
    }

    #[test]
    fn tween_velocity_scaling_preserves_representable_subnormal() {
        let curve = Curve::cubic_bezier(CubicBezier::new(0.25, 5.625e29, 0.75, -5.625e29).unwrap());
        let derivative = curve.velocity(0.5);
        let smallest = f64::from_bits(1);
        let sim = TweenSimulation::new(0.0, smallest, Duration::MAX, curve);

        let sample = sim.sample(Duration::MAX / 2);
        let expected = smallest * derivative / Duration::MAX.as_secs_f64();

        assert_ne!(expected, 0.0);
        assert_eq!(sample.velocity, expected);
        assert!(sample.velocity.is_subnormal(), "got {sample:?}");
    }

    #[test]
    fn extreme_affine_interpolation_fails_only_when_result_is_unrepresentable() {
        assert_eq!(interpolate(-f64::MAX, f64::MAX, 0.5), 0.0);
        assert_eq!(interpolate(-f64::MAX, 0.0, 2.0), f64::MAX);
        assert_eq!(interpolate(f64::MAX, f64::MIN_POSITIVE, 2.0), -f64::MAX);
        let cancellation = interpolate(f64::MAX, f64::MAX * 0.4, 2.5);
        assert!(cancellation.is_finite(), "got {cancellation}");
        assert!(cancellation < 0.0, "got {cancellation}");
        assert!(!interpolate(-f64::MAX / 2.0, f64::MAX / 2.0, 2.0).is_finite());
    }

    #[test]
    fn multiply_divide_preserves_representable_extremes() {
        let smallest = f64::from_bits(1);

        assert_eq!(multiply_divide(f64::MAX, 2.0, 2.0), f64::MAX);
        assert_eq!(multiply_divide(smallest, smallest, smallest), smallest);
        assert_ne!(
            multiply_divide(smallest, 1.5e30, Duration::MAX.as_secs_f64()),
            0.0
        );
        assert!(multiply_divide(f64::MAX, 2.0, 1.0).is_infinite());
        assert_eq!(multiply_divide(smallest, smallest, 1.0), 0.0);
    }

    #[test]
    fn tween_rejects_non_finite_endpoints() {
        for (begin, end) in [
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
            (f64::NEG_INFINITY, 1.0),
        ] {
            assert!(
                std::panic::catch_unwind(|| {
                    TweenSimulation::new(begin, end, Duration::from_secs(1), Curve::Linear)
                })
                .is_err(),
                "accepted begin {begin}, end {end}"
            );
        }
    }

    #[test]
    fn tween_simulation_starts_at_begin_and_ends_at_end() {
        let sim = TweenSimulation::new(10.0, 30.0, Duration::from_millis(100), Curve::Linear);
        assert!((sim.sample(Duration::ZERO).value - 10.0).abs() < 1e-6);
        assert!((sim.sample(Duration::from_millis(100)).value - 30.0).abs() < 1e-6);
        assert!((sim.sample(Duration::from_millis(50)).value - 20.0).abs() < 1e-6);
    }

    #[test]
    fn tween_simulation_unit_constructor_produces_zero_to_one_range() {
        let sim = TweenSimulation::unit(Duration::from_millis(100), Curve::Linear);
        assert!((sim.sample(Duration::ZERO).value - 0.0).abs() < 1e-6);
        assert!((sim.sample(Duration::from_millis(100)).value - 1.0).abs() < 1e-6);
        assert!((sim.sample(Duration::from_millis(50)).value - 0.5).abs() < 1e-6);
    }

    #[test]
    fn tween_simulation_is_finished_at_or_after_duration() {
        let sim = TweenSimulation::unit(Duration::from_millis(100), Curve::Linear);
        assert!(!sim.sample(Duration::ZERO).finished);
        assert!(!sim.sample(Duration::from_millis(99)).finished);
        assert!(sim.sample(Duration::from_millis(100)).finished);
        assert!(sim.sample(Duration::from_millis(500)).finished);
    }

    #[test]
    fn tween_simulation_zero_duration_snaps_to_end() {
        let sim = TweenSimulation::new(5.0, 12.0, Duration::ZERO, Curve::EaseInOut);
        let sample = sim.sample(Duration::ZERO);
        assert!((sample.value - 12.0).abs() < 1e-6);
        assert!(sample.finished);
        assert!((sample.velocity - 0.0).abs() < 1e-6);
    }

    #[test]
    fn tween_simulation_linear_velocity_matches_range_over_duration() {
        // Linear 0 → 1 over 2s: velocity is 0.5 units/sec.
        let unit = TweenSimulation::unit(Duration::from_secs(2), Curve::Linear);
        let v_unit = unit.sample(Duration::from_secs(1)).velocity;
        assert!((v_unit - 0.5).abs() < 1e-2, "unit: {v_unit}");

        // Linear 10 → 30 over 2s: range 20 / 2s = 10 units/sec.
        let sim = TweenSimulation::new(10.0, 30.0, Duration::from_secs(2), Curve::Linear);
        let v = sim.sample(Duration::from_secs(1)).velocity;
        assert!((v - 10.0).abs() < 1e-2, "ranged: {v}");
    }

    #[test]
    fn tween_simulation_ease_in_out_velocity_peaks_at_midpoint() {
        let sim = TweenSimulation::unit(Duration::from_millis(400), Curve::EaseInOut);
        let v_start = sim.sample(Duration::ZERO).velocity.abs();
        let v_mid = sim.sample(Duration::from_millis(200)).velocity.abs();
        let v_end = sim.sample(Duration::from_millis(400)).velocity.abs();
        assert!(v_mid > v_start);
        assert!(v_mid > v_end);
    }
}
