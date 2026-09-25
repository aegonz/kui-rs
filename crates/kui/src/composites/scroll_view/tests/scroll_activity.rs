//! ScrollActivity state machine tests (was: mod scroll_activity).

use super::support::*;

use std::time::{Duration, Instant};

#[test]
fn momentum_settling_returns_activity_to_idle() {
    // Drive MomentumState directly to verify the controller-driven
    // settling path: start a friction decay, drive the binding far
    // past the settling deadline, verify is_active() flips to false
    // (the status listener clears the kind cell on Completed).
    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0));
    let tx = crate::app::wake::WakeSlot::new();
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
    let registry = Arc::new(DirtyRegistry::new());
    let mut momentum = crate::composites::scroll_physics::MomentumState::new(
        crate::composites::scroll_physics::ScrollPhysics::default(),
    );
    let id = crate::interaction::ElementId::new();
    momentum.attach(Arc::clone(&binding), registry, id);

    // Kick a Lines-delta decay so we go straight into friction
    // (no OS-inertia window).
    for i in 0..5_u64 {
        momentum.note_scroll(
            0.0,
            30.0,
            TouchPhase::Moved,
            crate::input::ScrollSource::Wheel,
            ScrollOffset::new(0.0, (i * 30) as f32),
            t0 + Duration::from_millis(i * 16),
        );
    }
    momentum.note_scroll(
        0.0,
        0.0,
        TouchPhase::Ended,
        crate::input::ScrollSource::Wheel,
        ScrollOffset::new(0.0, 150.0),
        t0 + Duration::from_millis(80),
    );
    assert!(momentum.is_active(), "decay should kick on Lines Ended");

    // Drive the binding well past the settling deadline. The friction
    // simulation's epsilon=5 px/s with friction=4.5 settles in ~600ms,
    // so 5 seconds is plenty.
    for i in 1..=100_u64 {
        let t = t0 + Duration::from_millis(i * 50);
        pump(&binding, t);
        if !momentum.is_active() {
            break;
        }
    }
    assert!(!momentum.is_active(), "momentum should have settled");
}

#[test]
fn set_activity_is_idempotent_for_idle() {
    let (mut element, _bounds) = make_interactive_vertical_scroll();
    // Calling set_activity(Idle) when already Idle must not cancel
    // momentum (since momentum isn't even ballistic-active here)
    // or mutate drag_axis.
    let pre_axis = element.scrollbar_drag_axis();
    element.set_activity(ScrollActivity::Idle);
    element.set_activity(ScrollActivity::Idle);
    assert!(matches!(element.activity, ScrollActivity::Idle));
    assert_eq!(element.scrollbar_drag_axis(), pre_axis);
}
