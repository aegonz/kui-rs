//! Framework-wide animation primitives.
//!
//! KUI animations are driven by the per-window
//! [`crate::scheduler::SchedulerBinding`]. Components register
//! [`crate::scheduler::Ticker`]s or attach [`AnimationController`]s on the
//! binding instead of spawning one task per animated widget, and
//! deterministic value interpolation stays testable through explicit
//! clock inputs.
//!
//! ## When to use what
//!
//! KUI exposes two complementary animation styles. Pick by where the
//! state lives:
//!
//! * **View-modifier animations** — when a `View::body`-level state
//!   change (selection, hover, pressed) should animate, reach for
//!   `.animation(animation, value)`, `.animated_opacity(...)`, or
//!   `.transition(...)`. These route through [`Transaction`]s and the
//!   reconciler retains animated state across rebuilds. SwiftUI-style.
//! * **Element-internal animations** — when state lives on an
//!   [`Element`] (cached layout-driven values like scroll offset, fade
//!   timers, scrollbar geometry) and the modifier surface doesn't
//!   expose it, retain one [`AnimationController`], drive it with a
//!   policy-resolved [`AnimationSpec`], and subscribe its typed [`Tween`]
//!   output through the element lifecycle. Scroll momentum is the reference
//!   pattern for persistent controllers; render-only fields use paint-lane
//!   subscriptions rather than rebuilding or laying out on every tick.
//!
//! [`AnimationPolicy`] is honored by both paths:
//!
//! * Modifier path: automatically through `Transaction::with_policy`
//!   and `AnimationSpec::resolve`.
//! * Element-internal path: explicitly through
//!   [`AnimationSpec::resolve`]. A `None` result means snap explicitly; the
//!   framework does not manufacture a zero-duration animation.
//!
//! [`Element`]: crate::component::Element

mod animated_field;
mod clock;
mod controller;
mod curve;
mod decay;
mod definition;
mod follower;
mod geometry;
mod keyframes;
mod lerp;
mod phase;
mod policy;
mod signal;
mod simulation;
mod transaction;
mod transition;

pub(crate) use animated_field::{AnimatedField, AnimationInvalidation};
pub use clock::{AnimationClock, FakeAnimationClock, SystemAnimationClock};
pub use controller::{
    AlwaysStoppedAnimation, Animation, AnimationCompletion, AnimationController, AnimationExt,
    AnimationFuture, AnimationStatus, CurvedAnimation, ListenerHandle, ProxyAnimation,
    ReverseAnimation, Tween,
};
pub use curve::{CubicBezier, Curve, Spring};
pub use decay::DecaySolver;
pub use definition::{
    AnimationChannel, AnimationSpec, AnimationSpecError, AnimationStep, ResolvedAnimationSpec,
};
pub use follower::Follower;
pub use geometry::{
    MatchedGeometryKey, MatchedGeometryNamespace, MatchedGeometryRegistry, MatchedGeometryRole,
};
pub use keyframes::{Keyframe, KeyframeInterpolation, Keyframes};
pub use kui_macros::Animatable;
pub use lerp::{Animatable, AnimatableData, AnimatablePair};
pub use phase::{PhaseAnimator, PhaseAnimatorState, advance_with};
pub use policy::AnimationPolicy;
pub use signal::{AnimatedSignal, AnimatedSlot};
pub use simulation::{
    BoundedFrictionSimulation, CompiledTimeline, FrictionSimulation, KeyframeSimulation,
    Simulation, SimulationSample, SpringSimulation, TweenSimulation,
};
pub use transaction::{Transaction, current_transaction, with_animation, with_transaction};
pub use transition::{
    BlurAmount, Edge, Transition, TransitionEffect, TransitionPhase, TransitionScale,
};
