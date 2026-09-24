//! Exponential-decay simulations for fling-style motion.

use std::time::Duration;

use super::{Simulation, SimulationSample};
use crate::animation::DecaySolver;

/// Pure exponential-decay simulation.
///
/// The surface slides from `start` with an initial `velocity` and
/// decelerates asymptotically toward `start + velocity / drag`. The
/// scroll-fling primitive — Flutter's `FrictionSimulation` ported onto
/// KUI's `Simulation` surface.
///
/// `sample(0).value == start`. Once residual velocity reaches the
/// configured `epsilon`, the simulation returns its asymptotic target
/// exactly while retaining the terminal velocity for hand-off.
///
/// The sample velocity can seed a follow-up spring when the slide hits a
/// boundary.
#[derive(Debug, Clone, Copy)]
pub struct FrictionSimulation {
    solver: DecaySolver,
    start: f64,
    velocity: f64,
    settling_at: Duration,
}

impl FrictionSimulation {
    /// Construct with `drag` (1/seconds; larger = faster deceleration),
    /// `start` position, and initial `velocity`.
    ///
    /// The settling threshold defaults to `0.05` units/sec — appropriate
    /// for pixel-space scroll velocities. Use [`Self::with_epsilon`] for
    /// finer-grained controls (subpixel layouts, gain-scaled inputs).
    ///
    /// # Panics
    ///
    /// Panics when the supplied values cannot form a finite, valid decay.
    #[must_use]
    pub fn new(drag: f64, start: f64, velocity: f64) -> Self {
        Self::with_epsilon(drag, start, velocity, 0.05)
    }

    /// Like [`Self::new`] but with an explicit settle threshold.
    ///
    /// # Panics
    ///
    /// Panics when `drag` or `epsilon` is not finite and strictly positive,
    /// when `start` or `velocity` is non-finite, or when the asymptotic
    /// target or settling duration is not representable.
    #[must_use]
    pub fn with_epsilon(drag: f64, start: f64, velocity: f64, epsilon: f64) -> Self {
        assert!(start.is_finite(), "FrictionSimulation start must be finite");
        let solver = DecaySolver::new(drag)
            .expect("FrictionSimulation drag must be finite and strictly positive");
        let settling = solver
            .settling_duration(velocity, epsilon)
            .expect("FrictionSimulation velocity and epsilon must be finite and epsilon positive");
        let simulation = Self {
            solver,
            start,
            velocity,
            settling_at: settling,
        };
        assert!(
            simulation.final_x().is_finite(),
            "FrictionSimulation asymptotic target must be finite"
        );
        simulation
    }

    /// Asymptotic target the simulation slides toward.
    #[inline]
    #[must_use]
    pub fn final_x(&self) -> f64 {
        self.start + self.solver.target_offset(self.velocity)
    }

    /// Settling duration as computed at construction. Cached so
    /// terminal detection is O(1).
    #[inline]
    #[must_use]
    pub const fn settling_duration(&self) -> Duration {
        self.settling_at
    }
}

impl Simulation for FrictionSimulation {
    fn sample(&self, t: Duration) -> SimulationSample {
        let finished = t >= self.settling_at;
        let sample_time = if finished { self.settling_at } else { t };
        let seconds = sample_time.as_secs_f64();
        SimulationSample {
            value: if finished {
                self.final_x()
            } else {
                self.start + self.solver.position(seconds, self.velocity)
            },
            velocity: self.solver.velocity(seconds, self.velocity),
            finished,
        }
    }
}

/// A `FrictionSimulation` clamped to `[min, max]`.
///
/// Once the underlying friction simulation reaches either bound, the
/// sample returns that bound exactly and retains the analytical crossing
/// velocity so a follow-up spring can continue without a motion seam.
///
/// Use for scroll-container fling that should stop at the content edge:
/// the friction does the slide, the bound truncates it, and the spring
/// (registered by the consumer after the friction completes) bounces.
#[derive(Debug, Clone, Copy)]
pub struct BoundedFrictionSimulation {
    inner: FrictionSimulation,
    min: f64,
    max: f64,
    boundary: Option<BoundaryHit>,
}

#[derive(Debug, Clone, Copy)]
struct BoundaryHit {
    elapsed_seconds: f64,
    value: f64,
    velocity: f64,
}

impl BoundedFrictionSimulation {
    /// Wrap `inner` with `[min, max]` clamping. `min` must be `<= max`.
    ///
    /// # Panics
    /// Panics if `min > max`. Bounds are a deliberate consumer-side
    /// constraint; an inverted range indicates a programming error and
    /// we'd rather surface it loudly than silently truncate motion.
    #[must_use]
    pub fn new(inner: FrictionSimulation, min: f64, max: f64) -> Self {
        assert!(
            min.is_finite() && max.is_finite() && min <= max,
            "BoundedFrictionSimulation bounds must be finite and min ({min}) must be <= max ({max})",
        );
        let boundary = Self::find_boundary(inner, min, max);
        Self {
            inner,
            min,
            max,
            boundary,
        }
    }

    /// Whether the unbounded position at time `t` is outside the clamp
    /// range. Consumers may query this after receiving a finished sample
    /// to decide whether to chain into a rubber-band simulation.
    #[inline]
    #[must_use]
    pub fn hit_boundary(&self, t: Duration) -> bool {
        self.boundary
            .is_some_and(|boundary| t.as_secs_f64() >= boundary.elapsed_seconds)
    }

    fn find_boundary(inner: FrictionSimulation, min: f64, max: f64) -> Option<BoundaryHit> {
        if inner.start < min {
            return Some(BoundaryHit {
                elapsed_seconds: 0.0,
                value: min,
                velocity: inner.velocity,
            });
        }
        if inner.start > max {
            return Some(BoundaryHit {
                elapsed_seconds: 0.0,
                value: max,
                velocity: inner.velocity,
            });
        }

        let drag = inner.solver.friction();
        let (bound, distance) = if inner.velocity > 0.0 {
            let distance = max - inner.start;
            if drag * distance >= inner.velocity {
                return None;
            }
            (max, distance)
        } else if inner.velocity < 0.0 {
            let distance = min - inner.start;
            if drag * distance <= inner.velocity {
                return None;
            }
            (min, distance)
        } else {
            return None;
        };
        let fraction = drag * distance / inner.velocity;
        let crossing_seconds = -(-fraction).ln_1p() / drag;
        let settling_seconds = inner.settling_at.as_secs_f64();
        let elapsed_seconds = crossing_seconds.min(settling_seconds);
        Some(BoundaryHit {
            elapsed_seconds,
            value: bound,
            velocity: if crossing_seconds <= settling_seconds {
                inner.velocity - drag * distance
            } else {
                inner.solver.velocity(settling_seconds, inner.velocity)
            },
        })
    }
}

impl Simulation for BoundedFrictionSimulation {
    fn sample(&self, t: Duration) -> SimulationSample {
        if let Some(boundary) = self
            .boundary
            .filter(|boundary| t.as_secs_f64() >= boundary.elapsed_seconds)
        {
            return SimulationSample {
                value: boundary.value,
                velocity: boundary.velocity,
                finished: true,
            };
        }
        let sample = self.inner.sample(t);
        SimulationSample {
            value: sample.value.clamp(self.min, self.max),
            ..sample
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friction_returns_asymptotic_target_when_finished() {
        let sim = FrictionSimulation::new(2.0, 100.0, 50.0);

        let sample = sim.sample(sim.settling_duration() + Duration::from_secs(1));

        assert_eq!(sample.value, sim.final_x());
        assert!(
            sample.velocity > 0.0,
            "terminal handoff velocity was discarded"
        );
        assert!(sample.finished);
    }

    #[test]
    fn bounded_friction_returns_bound_and_crossing_velocity() {
        let inner = FrictionSimulation::new(0.5, 0.0, 500.0);
        let bounded = BoundedFrictionSimulation::new(inner, -100.0, 50.0);

        let sample = bounded.sample(Duration::from_secs(1));

        assert_eq!(sample.value, 50.0);
        assert!((sample.velocity - 475.0).abs() < 1e-9, "got {sample:?}");
        assert!(sample.finished);
    }

    #[test]
    fn bounded_friction_preserves_negative_crossing_velocity() {
        let inner = FrictionSimulation::new(2.0, 100.0, -400.0);
        let bounded = BoundedFrictionSimulation::new(inner, 25.0, 200.0);

        let sample = bounded.sample(Duration::from_secs(1));

        assert_eq!(sample.value, 25.0);
        assert_eq!(sample.velocity, -250.0);
        assert!(sample.finished);
    }

    #[test]
    fn bounded_friction_treats_terminal_snap_past_bound_as_boundary_hit() {
        let inner = FrictionSimulation::new(1.0, 0.0, 1.0);
        let settling_at = inner.settling_duration();
        let bounded = BoundedFrictionSimulation::new(inner, -1.0, 0.999_99);

        let sample = bounded.sample(settling_at);

        assert_eq!(sample.value, 0.999_99);
        assert!(sample.finished);
        assert!(bounded.hit_boundary(settling_at));
        assert!((sample.velocity - 0.05).abs() < 1e-8, "got {sample:?}");
    }

    #[test]
    fn bounded_friction_uses_authored_drag_at_large_positive_origin() {
        let start = 1e16;
        let inner = FrictionSimulation::new(1.0, start, 3.0);
        let bounded = BoundedFrictionSimulation::new(inner, start - 100.0, start + 2.0);

        assert!(!bounded.hit_boundary(Duration::from_secs(1)));
        let sample = bounded.sample(Duration::from_secs(2));

        assert_eq!(sample.value, start + 2.0);
        assert_eq!(sample.velocity, 1.0);
        assert!(sample.finished);
    }

    #[test]
    fn bounded_friction_uses_authored_drag_at_large_negative_origin() {
        let start = -1e16;
        let inner = FrictionSimulation::new(1.0, start, -3.0);
        let bounded = BoundedFrictionSimulation::new(inner, start - 2.0, start + 100.0);

        assert!(!bounded.hit_boundary(Duration::from_secs(1)));
        let sample = bounded.sample(Duration::from_secs(2));

        assert_eq!(sample.value, start - 2.0);
        assert_eq!(sample.velocity, -1.0);
        assert!(sample.finished);
    }

    #[test]
    fn friction_simulation_starts_at_start_value() {
        let sim = FrictionSimulation::new(2.0, 100.0, 50.0);
        assert!((sim.sample(Duration::ZERO).value - 100.0).abs() < 1e-6);
    }

    #[test]
    fn friction_simulation_converges_toward_target_offset() {
        let sim = FrictionSimulation::new(2.0, 0.0, 10.0);
        let target = sim.final_x();
        let late = sim.sample(Duration::from_secs(5)).value;
        assert!(
            (late - target).abs() < 0.5,
            "late = {late}, target = {target}",
        );
    }

    #[test]
    fn friction_simulation_velocity_decays_toward_zero() {
        let sim = FrictionSimulation::new(5.0, 0.0, 10.0);
        let early = sim.sample(Duration::ZERO).velocity.abs();
        let late = sim.sample(Duration::from_secs(2)).velocity.abs();
        assert!(late < early);
        assert!(
            late < 0.1,
            "residual velocity should be near zero, got {late}"
        );
    }

    #[test]
    fn friction_simulation_is_finished_after_settling_duration() {
        let sim = FrictionSimulation::new(3.0, 0.0, 10.0);
        assert!(!sim.sample(Duration::ZERO).finished);
        let after = sim.settling_duration() + Duration::from_millis(1);
        assert!(sim.sample(after).finished);
    }

    #[test]
    fn bounded_friction_clamps_position_at_max() {
        let inner = FrictionSimulation::new(0.5, 0.0, 500.0);
        let bounded = BoundedFrictionSimulation::new(inner, -100.0, 50.0);
        // Inner slides past 50 quickly; bounded should saturate.
        let pos = bounded.sample(Duration::from_millis(100)).value;
        assert!(pos <= 50.0, "expected clamp at 50, got {pos}");
    }

    #[test]
    fn bounded_friction_is_finished_when_hit_boundary() {
        let inner = FrictionSimulation::new(0.5, 0.0, 500.0);
        let bounded = BoundedFrictionSimulation::new(inner, -100.0, 50.0);
        assert!(!bounded.sample(Duration::ZERO).finished);
        // After enough drift to cross 50, the sample is finished.
        assert!(bounded.sample(Duration::from_secs(1)).finished);
    }

    #[test]
    fn bounded_friction_retains_crossing_velocity_past_boundary() {
        let inner = FrictionSimulation::new(0.5, 0.0, 500.0);
        let bounded = BoundedFrictionSimulation::new(inner, -100.0, 50.0);
        assert_eq!(bounded.sample(Duration::from_secs(1)).velocity, 475.0);
    }

    #[test]
    #[should_panic(expected = "min")]
    fn bounded_friction_panics_when_min_exceeds_max() {
        let inner = FrictionSimulation::new(0.5, 0.0, 100.0);
        let _ = BoundedFrictionSimulation::new(inner, 50.0, -50.0);
    }
}
