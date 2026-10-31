//! Fired-lane demand through the offscreen harness (KUI v2 V1, demand-api),
//! on the production frame loop: each pump is one native slot (test-harness
//! plan HA3).

use std::time::Duration;

use kui::component::Empty;
use kui::frame::{Activity, ActivityState, ControlFlow, FOREGROUND, FrameInfo, Lane};
use kui_test::Harness;

#[test]
fn a_paint_registration_fires_on_every_pump() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    let _frames = h
        .scheduler()
        .on_frame(Lane::Paint, Activity::Essential, None, |_: &FrameInfo| {
            ControlFlow::Continue
        })
        .endless();
    for _ in 0..4 {
        h.pump();
        assert!(h.last_fired_lanes().contains(Lane::Paint));
    }
    assert_eq!(h.registration_stats().endless, 1);
}

#[test]
fn last_fired_lanes_resets_on_a_pump_without_firings() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    let frames = h
        .scheduler()
        .on_frame(Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
    h.pump();
    assert!(h.last_fired_lanes().contains(Lane::Paint));

    frames.pause();
    h.pump();
    assert!(
        h.last_fired_lanes().is_empty(),
        "a clean pump replaces the previous pump's fired lanes"
    );
}

#[test]
fn ambient_registrations_pause_while_the_harness_reports_a_background_window() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    let _pulse = h
        .scheduler()
        .on_frame(Lane::Paint, Activity::Ambient, None, |_: &FrameInfo| {
            ControlFlow::Continue
        })
        .endless();
    h.set_activity(ActivityState {
        key: false,
        ..FOREGROUND
    });
    // 40 ms passes the Ambient cap (30 fps), so only the pause keeps the
    // pulse from firing. The activity change asks for one frame: the pulse
    // fires neither in it nor in the slot after it. Each pump is checked on
    // its own, because a pulse that fired in the first would be held back
    // in the second by the cap alone.
    h.advance_time(Duration::from_millis(40));
    h.pump();
    assert!(
        h.last_fired_lanes().is_empty(),
        "the activity change's frame fires no paused pulse"
    );
    h.pump();
    assert!(
        h.last_fired_lanes().is_empty(),
        "the slot after the activity change fires no paused pulse"
    );
    assert_eq!(h.registration_stats().paused, 1);
    h.set_activity(FOREGROUND);
    h.advance_time(Duration::from_millis(40));
    h.pump();
    assert!(h.last_fired_lanes().contains(Lane::Paint));
}

/// STATE-13 closed offscreen, the offscreen half of AT-12: the spinner's
/// firing is Paint demand on every slot.
#[test]
fn a_spinner_fires_paint_on_every_slot() {
    use kui::composites::Spinner;

    let mut h = Harness::new(|| Box::new(Spinner::new()));
    h.pump();
    for _ in 0..10 {
        h.pump();
        assert!(h.last_fired_lanes().contains(Lane::Paint));
    }
    let stats = h.registration_stats();
    assert_eq!(stats.endless, 1, "{stats:?}");
    assert_eq!(stats.finite, 0, "{stats:?}");
}
