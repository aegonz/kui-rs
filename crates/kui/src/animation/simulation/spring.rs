//! Damped spring physics simulation.

use std::time::Duration;

use super::{Simulation, SimulationSample};
use crate::animation::Spring;

/// A `Simulation` that drives a position from `start` toward `end`
/// through a damped spring.
///
/// Optionally seeded with an initial `velocity`. Wraps the [`Spring`]
/// solver to expose the standard `Simulation` surface.
///
/// `sample(0).value == start`; finite springs return `end` exactly once
/// the settling-duration estimate is reached. Undamped springs are
/// continuous and never manufacture a terminal sample.
///
/// Use this for gesture-driven motion (button press → release bounce,
/// scroll-edge rubber-band, sheet snap). Velocity hand-off is built in:
/// when a previous simulation surrenders control at a boundary, pass
/// the previous terminal sample's velocity here to maintain continuous
/// perceived motion.
#[derive(Debug, Clone, Copy)]
pub struct SpringSimulation {
    spring: Spring,
    start: f64,
    end: f64,
    velocity: f64,
    settling_at: Option<Duration>,
}

impl SpringSimulation {
    /// Construct a spring simulation from `start` to `end` with the
    /// given initial `velocity` (position units per second). The
    /// settling duration is estimated from the spring's damping
    /// envelope.
    ///
    /// # Panics
    ///
    /// Panics when `start`, `end`, or `velocity` is non-finite, or when
    /// the finite spring's settling duration is not representable.
    #[must_use]
    pub fn new(spring: Spring, start: f64, end: f64, velocity: f64) -> Self {
        assert!(start.is_finite(), "SpringSimulation start must be finite");
        assert!(end.is_finite(), "SpringSimulation end must be finite");
        assert!(
            velocity.is_finite(),
            "SpringSimulation velocity must be finite"
        );
        let settling = spring
            .settling_duration(start - end, velocity)
            .expect("validated spring simulation must have a representable settling duration");
        Self {
            spring,
            start,
            end,
            velocity,
            settling_at: settling,
        }
    }

    /// Target equilibrium value.
    #[inline]
    #[must_use]
    pub const fn end(&self) -> f64 {
        self.end
    }

    /// Time at which the spring is expected to have settled within
    /// `Spring::epsilon` of `end`, or `None` for an undamped spring.
    #[inline]
    #[must_use]
    pub const fn settling_duration(&self) -> Option<Duration> {
        self.settling_at
    }
}

impl Simulation for SpringSimulation {
    fn sample(&self, t: Duration) -> SimulationSample {
        if t.is_zero() && self.settling_at != Some(Duration::ZERO) {
            return SimulationSample {
                value: self.start,
                velocity: self.velocity,
                finished: false,
            };
        }
        let finished_at = self.settling_at.filter(|settling_at| t >= *settling_at);
        let sample_time = finished_at.unwrap_or(t);
        let (offset, velocity) = self.spring.solve(
            sample_time.as_secs_f64(),
            self.start - self.end,
            self.velocity,
        );
        SimulationSample {
            value: if finished_at.is_some() {
                self.end
            } else {
                self.end + offset
            },
            velocity,
            finished: finished_at.is_some(),
        }
    }

    fn is_continuous(&self) -> bool {
        self.settling_at.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn underdamped() -> Spring {
        Spring::from_response_damping_ratio(0.4, 0.7).unwrap()
    }

    #[test]
    fn spring_returns_exact_target_when_finished() {
        let sim = SpringSimulation::new(underdamped(), -250.0, 72.5, 19.0);

        let sample = sim.sample(sim.settling_duration().unwrap() + Duration::from_secs(1));

        assert_eq!(sample.value, 72.5);
        assert!(sample.finished);
    }

    #[test]
    fn spring_exposes_supplied_initial_velocity() {
        let sim = SpringSimulation::new(underdamped(), 10.0, 20.0, -37.25);

        let sample = sim.sample(Duration::ZERO);

        assert_eq!(sample.value, 10.0);
        assert_eq!(sample.velocity, -37.25);
        assert!(!sample.finished);
    }

    #[test]
    fn undamped_spring_is_a_continuous_simulation() {
        let spring = Spring::new(1.0, 100.0, 0.0).unwrap();
        let sim = SpringSimulation::new(spring, 0.0, 1.0, 0.0);

        assert!(sim.is_continuous());
        assert_eq!(sim.settling_duration(), None);
        assert!(!sim.sample(Duration::from_secs(1_000)).finished);
    }

    #[test]
    fn sub_epsilon_undamped_displacement_remains_continuous() {
        let spring = Spring::new(1.0, 100.0, 0.0).unwrap();
        let sim = SpringSimulation::new(spring, 0.004, 0.0, 0.0);

        assert!(sim.is_continuous());
        assert_eq!(sim.settling_duration(), None);
        assert_eq!(sim.sample(Duration::ZERO).value, 0.004);
        assert!(!sim.sample(Duration::from_secs(1)).finished);
    }

    #[test]
    fn sub_epsilon_damped_state_does_not_finish_before_future_acceleration() {
        let spring = Spring::new(1.0, 100.0, 10.0).unwrap();
        let sim = SpringSimulation::new(spring, 0.004, 0.0, 0.0);

        assert!(sim.settling_duration().unwrap() > Duration::ZERO);
        assert_eq!(sim.sample(Duration::ZERO).value, 0.004);
        assert!(!sim.sample(Duration::ZERO).finished);
        assert!(sim.sample(Duration::from_millis(20)).velocity.abs() > 0.005);
    }

    #[test]
    fn spring_simulation_starts_at_start_value() {
        let sim = SpringSimulation::new(underdamped(), 0.0, 100.0, 0.0);
        assert!((sim.sample(Duration::ZERO).value - 0.0).abs() < 1e-3);
    }

    #[test]
    fn spring_simulation_converges_toward_end_value() {
        let sim = SpringSimulation::new(underdamped(), 0.0, 100.0, 0.0);
        let late = sim.sample(Duration::from_secs(2)).value;
        assert!((late - 100.0).abs() < 1.0, "expected near 100, got {late}");
    }

    #[test]
    fn spring_simulation_is_finished_after_settling_duration() {
        let sim = SpringSimulation::new(underdamped(), 0.0, 1.0, 0.0);
        assert!(!sim.sample(Duration::ZERO).finished);
        let after = sim.settling_duration().unwrap() + Duration::from_millis(1);
        assert!(sim.sample(after).finished);
    }

    #[test]
    fn spring_simulation_initial_velocity_kicks_position() {
        let still = SpringSimulation::new(underdamped(), 0.0, 1.0, 0.0);
        let kicked = SpringSimulation::new(underdamped(), 0.0, 1.0, 5.0);
        let t = Duration::from_millis(50);
        assert!(
            kicked.sample(t).value > still.sample(t).value,
            "kicked at {:?} = {} vs still {}",
            t,
            kicked.sample(t).value,
            still.sample(t).value,
        );
    }

    #[test]
    fn spring_simulation_reports_velocity_in_position_units_per_second() {
        let sim = SpringSimulation::new(underdamped(), 0.0, 1.0, 4.0);
        let v0 = sim.sample(Duration::ZERO).velocity;
        assert!(
            (v0 - 4.0).abs() < 0.5,
            "initial velocity should be near 4.0, got {v0}",
        );
    }
}
