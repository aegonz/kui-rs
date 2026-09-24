//! Keyframe-track simulation.

use std::time::Duration;

use super::{Simulation, SimulationSample};
use crate::animation::{KeyframeInterpolation, Keyframes};

/// A `Simulation` driven by a [`Keyframes`] track.
///
/// The track maps elapsed time onto a sampled `f64` progress value
/// (typically in `[0, 1]` but intermediate waypoints may overshoot).
/// Segment lookup is logarithmic and value plus analytical velocity are
/// evaluated together.
///
/// The terminal sample returns the last waypoint exactly and is marked
/// finished at `total_duration`.
#[derive(Debug, Clone)]
pub struct KeyframeSimulation {
    keyframes: Keyframes,
    duration: Duration,
}

impl KeyframeSimulation {
    /// Construct from a [`Keyframes`] track. The track's
    /// `total_duration()` becomes the simulation's settling time.
    #[must_use]
    pub fn new(keyframes: Keyframes) -> Self {
        let duration = keyframes.total_duration();
        Self {
            keyframes,
            duration,
        }
    }

    /// Total duration of the underlying track. Equivalent to the time
    /// at which the returned sample becomes terminal.
    #[inline]
    #[must_use]
    pub const fn duration(&self) -> Duration {
        self.duration
    }

    pub(super) fn sample_with_time_direction(
        &self,
        t: Duration,
        time_reversed: bool,
    ) -> SimulationSample {
        let finished = t >= self.duration;
        let frames = self.keyframes.frames();
        let (prev_index, next_index, local_t) = if finished {
            (frames.len() - 2, frames.len() - 1, 1.0)
        } else {
            let next_index = frames.partition_point(|frame| {
                if time_reversed && !t.is_zero() {
                    frame.time < t
                } else {
                    frame.time <= t
                }
            });
            let prev_index = next_index - 1;
            let prev = &frames[prev_index];
            let next = &frames[next_index];
            let local_t = (t - prev.time).as_secs_f64() / (next.time - prev.time).as_secs_f64();
            (prev_index, next_index, local_t)
        };
        let prev = &frames[prev_index];
        let next = &frames[next_index];
        let segment_duration = (next.time - prev.time).as_secs_f64();
        let start = f64::from(prev.value);
        let end = f64::from(next.value);
        let delta = end - start;

        let (value, velocity) = match &next.interpolation {
            KeyframeInterpolation::Hold => (if local_t >= 1.0 { end } else { start }, 0.0),
            KeyframeInterpolation::Linear => (start + delta * local_t, delta / segment_duration),
            KeyframeInterpolation::Curved(curve) => (
                start + delta * curve.sample(local_t),
                delta * curve.velocity(local_t) / segment_duration,
            ),
            KeyframeInterpolation::Cubic => {
                let m0 = self.keyframes.tangent_at(prev_index) * segment_duration;
                let m1 = self.keyframes.tangent_at(next_index) * segment_duration;
                let t2 = local_t * local_t;
                let t3 = t2 * local_t;
                let value = (2.0 * t3 - 3.0 * t2 + 1.0) * start
                    + (t3 - 2.0 * t2 + local_t) * m0
                    + (-2.0 * t3 + 3.0 * t2) * end
                    + (t3 - t2) * m1;
                let derivative = (6.0 * t2 - 6.0 * local_t) * start
                    + (3.0 * t2 - 4.0 * local_t + 1.0) * m0
                    + (-6.0 * t2 + 6.0 * local_t) * end
                    + (3.0 * t2 - 2.0 * local_t) * m1;
                (value, derivative / segment_duration)
            }
        };

        SimulationSample {
            value: if finished { end } else { value },
            velocity,
            finished,
        }
    }
}

impl Simulation for KeyframeSimulation {
    fn sample(&self, t: Duration) -> SimulationSample {
        self.sample_with_time_direction(t, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{CubicBezier, Curve, Keyframe, KeyframeInterpolation};

    fn linear_track() -> Keyframes {
        Keyframes::linear([
            (Duration::ZERO, 0.0),
            (Duration::from_millis(100), 2.0),
            (Duration::from_millis(200), 1.0),
        ])
        .unwrap()
    }

    #[test]
    fn hold_keyframe_reports_zero_velocity() {
        let sim = KeyframeSimulation::new(
            Keyframes::new(vec![
                Keyframe::new(Duration::ZERO, 0.0),
                Keyframe::new(Duration::from_millis(100), 1.0)
                    .interpolation(KeyframeInterpolation::Hold),
            ])
            .unwrap(),
        );

        let sample = sim.sample(Duration::from_millis(99));

        assert_eq!(sample.value, 0.0);
        assert_eq!(sample.velocity, 0.0);
        assert!(!sample.finished);
    }

    #[test]
    fn keyframe_linear_velocity_matches_segment_slope() {
        let sim = KeyframeSimulation::new(linear_track());

        assert_eq!(sim.sample(Duration::from_millis(50)).velocity, 20.0);
        assert_eq!(sim.sample(Duration::from_millis(150)).velocity, -10.0);
    }

    #[test]
    fn keyframe_cubic_velocity_is_continuous_at_waypoint() {
        let waypoint = Duration::from_millis(100);
        let sim = KeyframeSimulation::new(
            Keyframes::new(vec![
                Keyframe::new(Duration::ZERO, 0.0),
                Keyframe::new(waypoint, 0.2).interpolation(KeyframeInterpolation::Cubic),
                Keyframe::new(Duration::from_millis(400), 1.0)
                    .interpolation(KeyframeInterpolation::Cubic),
            ])
            .unwrap(),
        );

        let left = sim.sample(waypoint - Duration::from_nanos(1)).velocity;
        let right = sim.sample(waypoint).velocity;

        assert!((left - right).abs() < 1e-6, "left {left}, right {right}");
    }

    #[test]
    fn curved_keyframe_preserves_finite_derivative_beyond_f32_range() {
        let curve = Curve::cubic_bezier(CubicBezier::new(0.25, f32::MAX, 0.75, -f32::MAX).unwrap());
        let sim = KeyframeSimulation::new(
            Keyframes::new(vec![
                Keyframe::new(Duration::ZERO, 0.0),
                Keyframe::new(Duration::from_secs(1), 1.0)
                    .interpolation(KeyframeInterpolation::Curved(curve)),
            ])
            .unwrap(),
        );

        let sample = sim.sample(Duration::from_millis(500));

        assert!(sample.value.is_finite(), "got {sample:?}");
        assert!(sample.velocity.is_finite(), "got {sample:?}");
        assert!(
            sample.velocity < -f64::from(f32::MAX),
            "derivative narrowed: {sample:?}"
        );
    }

    #[test]
    fn keyframe_lookup_handles_one_hundred_thousand_frames() {
        const FRAME_COUNT: usize = 100_000;
        let frames = (0..FRAME_COUNT)
            .map(|index| {
                Keyframe::new(
                    Duration::from_micros(index as u64),
                    index as f32 / (FRAME_COUNT - 1) as f32,
                )
            })
            .collect();
        let sim = KeyframeSimulation::new(Keyframes::new(frames).unwrap());

        let sample = sim.sample(Duration::from_millis(75));

        assert_eq!(sample.value, f64::from(75_000_f32 / 99_999_f32));
        assert!(!sample.finished);
    }

    #[test]
    fn keyframe_simulation_starts_at_first_waypoint() {
        let sim = KeyframeSimulation::new(linear_track());
        assert!((sim.sample(Duration::ZERO).value - 0.0).abs() < 1e-6);
    }

    #[test]
    fn keyframe_simulation_ends_at_last_waypoint() {
        let sim = KeyframeSimulation::new(linear_track());
        assert!((sim.sample(Duration::from_millis(200)).value - 1.0).abs() < 1e-6);
        assert!((sim.sample(Duration::from_millis(500)).value - 1.0).abs() < 1e-6);
    }

    #[test]
    fn keyframe_simulation_samples_midpoints() {
        let sim = KeyframeSimulation::new(linear_track());
        assert!((sim.sample(Duration::from_millis(50)).value - 1.0).abs() < 1e-3);
        assert!((sim.sample(Duration::from_millis(150)).value - 1.5).abs() < 1e-3);
    }

    #[test]
    fn keyframe_simulation_is_finished_at_total_duration() {
        let sim = KeyframeSimulation::new(linear_track());
        assert!(!sim.sample(Duration::ZERO).finished);
        assert!(!sim.sample(Duration::from_millis(199)).finished);
        assert!(sim.sample(Duration::from_millis(200)).finished);
    }

    #[test]
    fn keyframe_simulation_velocity_reports_segment_slope() {
        let sim = KeyframeSimulation::new(linear_track());
        // First segment rises 2.0 over 100ms → slope 20/sec.
        let v_up = sim.sample(Duration::from_millis(50)).velocity;
        assert!((v_up - 20.0).abs() < 1.0, "expected ~20, got {v_up}");
        // Second segment falls 1.0 over 100ms → slope -10/sec.
        let v_down = sim.sample(Duration::from_millis(150)).velocity;
        assert!((v_down + 10.0).abs() < 1.0, "expected ~-10, got {v_down}");
    }

    #[test]
    fn keyframe_simulation_hold_interpolation_settles_until_snap() {
        let sim = KeyframeSimulation::new(
            Keyframes::new(vec![
                Keyframe::new(Duration::ZERO, 0.0),
                Keyframe::new(Duration::from_millis(100), 1.0)
                    .interpolation(KeyframeInterpolation::Hold),
            ])
            .unwrap(),
        );
        assert!((sim.sample(Duration::from_millis(50)).value - 0.0).abs() < 1e-6);
        assert!((sim.sample(Duration::from_millis(100)).value - 1.0).abs() < 1e-6);
    }
}
