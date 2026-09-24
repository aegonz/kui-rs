//! Physics-based animation simulations.
//!
//! [`Simulation`] is the primitive that drives an
//! [`AnimationController`](crate::animation::AnimationController)'s
//! position over time. A `Simulation` produces one coherent
//! [`SimulationSample`] containing position, velocity, and completion
//! state so the host never evaluates the same simulation more than once
//! per frame.
//!
//! Mirrors Flutter's `dart:physics` `Simulation` API. Concrete
//! implementations cover the standard animation shapes:
//!
//! * [`TweenSimulation`] — `Curve` over a fixed `Duration`, output in
//!   its configured absolute range. The default building block for explicit transitions
//!   (opacity fades, size morphs, anything that has a start, end, and
//!   timing).
//! * [`SpringSimulation`] — mass / stiffness / damping physics. Use for
//!   springy, retargetable motion (button press states, hand-off from a
//!   gesture into a settling bounce).
//! * [`FrictionSimulation`] — pure exponential decay. The scroll-fling
//!   primitive: the surface slides with an initial velocity and
//!   decelerates asymptotically.
//! * [`BoundedFrictionSimulation`] — `FrictionSimulation` clamped to a
//!   `[min, max]` range. Stops the slide at the content boundary
//!   without overshooting and returns a finished sample carrying the
//!   crossing velocity for a follow-up rubber-band spring.
//! * [`KeyframeSimulation`] — waypoint interpolation over a track of
//!   `Keyframe` entries. Use for choreographed sequences with multiple
//!   intermediate values.
//!
//! Custom simulations are first-class: any `Send + Sync + 'static`
//! impl can be passed to
//! [`AnimationController::animate_with`](crate::animation::AnimationController::animate_with).

use std::time::Duration;

mod friction;
mod keyframe;
mod spring;
mod timeline;
mod tween;

pub use friction::{BoundedFrictionSimulation, FrictionSimulation};
pub use keyframe::KeyframeSimulation;
pub use spring::SpringSimulation;
pub use timeline::CompiledTimeline;
pub use tween::TweenSimulation;

/// One coherent evaluation of a [`Simulation`].
///
/// Terminal samples retain their boundary velocity so a controller can
/// hand motion off to another simulation without resampling or inventing
/// a zero-velocity seam.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimulationSample {
    /// Position in the simulation's coordinate space.
    pub value: f64,
    /// Position units per second at this sample's boundary.
    pub velocity: f64,
    /// Whether this finite simulation has reached its exact terminal sample.
    pub finished: bool,
}

/// Time-parameterised position + velocity source.
///
/// `t` is elapsed time since the simulation started — the controller
/// owns the start instant and feeds elapsed values in. Implementations
/// should treat `t` as monotonic; the controller never rewinds.
///
/// Returned values are in `f64` to match the controller's value type.
/// Curve inputs remain normalized `f32`; physical spring and decay
/// calculations preserve `f64` consumer-space values throughout.
pub trait Simulation: Send + Sync + 'static {
    /// Evaluate position, velocity, and completion at elapsed time `t`.
    ///
    /// Units are simulation-specific: [`TweenSimulation`] returns its
    /// configured absolute range, spring and friction simulations return
    /// consumer-space positions, and [`KeyframeSimulation`] returns the
    /// track's authored range.
    #[must_use]
    fn sample(&self, t: Duration) -> SimulationSample;

    /// Whether this simulation requires sampling forever.
    ///
    /// Finite simulations return `false`; undamped springs and compiled
    /// forever-repeat timelines override this so the controller marks its
    /// frame registration endless when the simulation is installed.
    #[must_use]
    fn is_continuous(&self) -> bool {
        false
    }
}

impl<S: Simulation + ?Sized> Simulation for Box<S> {
    #[inline]
    fn sample(&self, t: Duration) -> SimulationSample {
        (**self).sample(t)
    }

    #[inline]
    fn is_continuous(&self) -> bool {
        (**self).is_continuous()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ContinuousProbe;

    impl Simulation for ContinuousProbe {
        fn sample(&self, elapsed: Duration) -> SimulationSample {
            SimulationSample {
                value: elapsed.as_secs_f64(),
                velocity: 1.0,
                finished: false,
            }
        }

        fn is_continuous(&self) -> bool {
            true
        }
    }

    #[test]
    fn boxed_simulation_uses_the_unified_contract() {
        let simulation: Box<ContinuousProbe> = Box::new(ContinuousProbe);

        assert_eq!(
            simulation.sample(Duration::from_millis(250)),
            SimulationSample {
                value: 0.25,
                velocity: 1.0,
                finished: false,
            }
        );
        assert!(simulation.is_continuous());
    }
}
