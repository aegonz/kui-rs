//! T0: a wake whose slot is free renders within 1 ms (V0's capped sleep and
//! ms-rounded timers delayed it; MR-01, MR-03).

mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::Sim;
use kui_frame::{ControlFlow, FrameKind, SchedulerEvent, VsyncSource};

const WITHIN: Duration = Duration::from_millis(1);

fn first_frame_after(sim: &Sim, at: Instant) -> common::Frame {
    *sim.frames
        .iter()
        .find(|f| f.at >= at)
        .expect("a frame after the event")
}

fn assert_renders_within(sim: &Sim, event_at: Instant, kind: FrameKind) {
    let frame = first_frame_after(sim, event_at);
    assert_eq!(frame.info.kind, kind);
    assert!(
        frame.at - event_at <= WITHIN,
        "{kind:?} rendered {:?} after its wake",
        frame.at - event_at
    );
}

#[test]
fn quiet_pointer_key_and_geometry_render_at_once() {
    let mut sim = Sim::steady(200);
    let pointer_at = sim.vsync(20) + Duration::from_micros(3_100);
    let key_at = sim.vsync(40) + Duration::from_micros(5_900);
    let geometry_at = sim.vsync(60) + Duration::from_micros(7_700);
    sim.pointer(pointer_at);
    sim.key(key_at);
    sim.at(geometry_at, SchedulerEvent::Geometry);
    let end = sim.vsync(80);
    sim.run_until(end);
    assert_renders_within(&sim, pointer_at, FrameKind::Input);
    assert_renders_within(&sim, key_at, FrameKind::Input);
    assert_renders_within(&sim, geometry_at, FrameKind::Resize);
    assert_eq!(sim.parks, 0);
}

#[test]
fn content_after_the_latch_point_renders_at_once() {
    let mut sim = Sim::steady(200);
    // Seed estimate 6.5 ms + m + h + a 1.8 ms: L(k) is V(k) + 0.033 ms.
    let late = sim.vsync(30) + Duration::from_millis(4);
    sim.content(late);
    let end = sim.vsync(50);
    sim.run_until(end);
    assert_renders_within(&sim, late, FrameKind::Content);
}

/// The scheduler's half of a deadline: the frame starts at it, and says so
/// in `FrameInfo::now` (its `begin` stays V(k)). The registry's half, that
/// the frame then fires the registration, is kui's
/// `loop_t0_integration::a_registration_deadline_inside_a_free_slot_fires_in_that_slot`.
#[test]
fn a_registration_deadline_renders_on_time() {
    let mut sim = Sim::steady(200);
    let deadline = sim.vsync(50) + Duration::from_micros(4_321);
    let fired = Rc::new(Cell::new(false));
    let seen = fired.clone();
    sim.on_frame = Box::new(move |_| {
        if seen.replace(true) {
            (true, ControlFlow::Break)
        } else {
            (true, ControlFlow::WaitUntil(deadline))
        }
    });
    let end = sim.vsync(70);
    sim.run_until(end);
    assert!(fired.get());
    assert_renders_within(&sim, deadline, FrameKind::Animation);
    let frame = first_frame_after(&sim, deadline);
    assert_eq!(frame.at, deadline);
    assert_eq!(frame.info.now, deadline, "the frame starts at the deadline");
    assert_eq!(frame.info.begin, sim.vsync(50), "in the deadline's slot");
}

#[test]
fn input_on_a_stopped_link_renders_at_once() {
    let mut sim = Sim::steady(400);
    let quiet = sim.vsync(100);
    sim.run_until(quiet);
    assert!(!sim.link.is_running(), "the link should have stopped");
    let at = sim.vsync(100) + Duration::from_micros(2_500);
    sim.pointer(at);
    let end = sim.vsync(120);
    sim.run_until(end);
    assert_renders_within(&sim, at, FrameKind::Input);
}
