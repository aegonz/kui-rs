//! T0: an idle window stops its link after 2 idle slots, and input on the
//! stopped link produces at once while the link restarts (MR-22).

mod common;

use std::time::Duration;

use common::Sim;
use kui_frame::{ActivityState, FrameKind, VsyncSource};

#[test]
fn the_link_stops_after_two_idle_slots() {
    let mut sim = Sim::steady(200);
    let at = sim.vsync(10) + Duration::from_millis(1);
    sim.content(at);
    let settle = sim.vsync(10) + Duration::from_millis(2);
    sim.run_until(settle);
    let delivered = sim.link.delivered();
    let end = sim.vsync(40);
    sim.run_until(end);
    // Ticks 11 (the frame's slot ends), 12 (idle 1) and 13 (idle 2, stop).
    assert_eq!(sim.link.delivered() - delivered, 3);
    assert!(!sim.link.is_running());
    assert!(!sim.sched.wants_link());
    assert_eq!(
        sim.published_between(settle, end).len(),
        0,
        "an idle window produced"
    );
}

#[test]
fn input_on_a_stopped_link_produces_at_once_and_restarts_it() {
    let mut sim = Sim::steady(400);
    let quiet = sim.vsync(100);
    sim.run_until(quiet);
    assert!(!sim.link.is_running());
    let at = sim.vsync(100) + Duration::from_micros(3_700);
    sim.pointer(at);
    let after = at + Duration::from_micros(10);
    sim.run_until(after);
    let frame = *sim.frames.last().unwrap();
    assert_eq!(frame.at, at);
    assert_eq!(frame.info.kind, FrameKind::Input);
    assert!(sim.link.is_running(), "the link restarts on input");
    let end = sim.vsync(130);
    sim.run_until(end);
    assert!(sim.published_per_slot().values().all(|n| *n == 1));
    assert!(!sim.link.is_running(), "and stops again once idle");
}

#[test]
fn a_restart_frame_and_the_first_tick_share_the_slot() {
    // An endless animation starts from input on a stopped link: the input
    // frame and the first tick land in the same slot, which gets one frame.
    let mut sim = Sim::jittered(400, 51);
    let quiet = sim.vsync(100);
    sim.run_until(quiet);
    assert!(!sim.link.is_running());
    sim.animate_forever();
    let at = sim.vsync(100) + Duration::from_micros(200);
    sim.pointer(at);
    let end = sim.vsync(200);
    sim.run_until(end);
    let per_slot = sim.published_per_slot();
    for slot in 100..199 {
        assert_eq!(
            per_slot.get(&slot),
            Some(&1),
            "published frames in slot {slot}"
        );
    }
}

#[test]
fn an_occluded_window_idles_and_repaints_when_exposed() {
    let mut sim = Sim::steady(200);
    sim.animate_forever();
    let hide = sim.vsync(20) + Duration::from_millis(4);
    let show = sim.vsync(60) + Duration::from_millis(1);
    sim.activity(
        hide,
        ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        },
    );
    sim.activity(show, ActivityState::ACTIVE);
    let mid = sim.vsync(40);
    sim.run_until(mid);
    assert!(!sim.link.is_running(), "an occluded window stops its link");
    let end = sim.vsync(80);
    sim.run_until(end);
    assert!(
        sim.published_between(hide, show).is_empty(),
        "produced while occluded"
    );
    let exposed = sim.published_between(show, end);
    assert!(!exposed.is_empty(), "nothing produced after exposure");
    assert_eq!(exposed[0].info.kind, FrameKind::Content);
    assert!(exposed[0].at - show <= Duration::from_millis(1));
    assert_eq!(sim.parks, 0);
}
