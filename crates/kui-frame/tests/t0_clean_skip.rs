//! T0: a clean frame (nothing published) consumes no slot and keeps
//! nothing alive.

mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use common::Sim;
use kui_frame::{ControlFlow, FrameKind, VsyncSource};

#[test]
fn a_clean_frame_gives_its_slot_back() {
    let mut sim = Sim::steady(200);
    let calls = Rc::new(Cell::new(0_u32));
    let counter = calls.clone();
    // Frame 1 is the initial frame; frame 2 (the pointer) finds nothing to
    // draw; frame 3 (content later in the same slot) publishes.
    sim.on_frame = Box::new(move |_| {
        counter.set(counter.get() + 1);
        (counter.get() != 2, ControlFlow::Break)
    });
    let pointer_at = sim.vsync(10) + Duration::from_millis(1);
    let content_at = sim.vsync(10) + Duration::from_millis(3);
    sim.pointer(pointer_at);
    sim.content(content_at);
    let end = sim.vsync(20);
    sim.run_until(end);
    let in_slot: Vec<_> = sim
        .frames
        .iter()
        .filter(|f| sim.physical_slot(f.at) == 10)
        .collect();
    assert_eq!(in_slot.len(), 2, "{in_slot:?}");
    assert!(!in_slot[0].published && in_slot[0].info.kind == FrameKind::Input);
    assert!(in_slot[1].published && in_slot[1].info.kind == FrameKind::Content);
    assert_eq!(
        in_slot[1].at, content_at,
        "the content frame waited for no slot"
    );
}

#[test]
fn clean_frames_do_not_keep_the_link_alive() {
    let mut sim = Sim::steady(200);
    let calls = Rc::new(Cell::new(0_u32));
    let counter = calls.clone();
    sim.on_frame = Box::new(move |_| {
        counter.set(counter.get() + 1);
        (counter.get() == 1, ControlFlow::Break)
    });
    for slot in [20, 21, 22] {
        let at = sim.vsync(slot) + Duration::from_millis(1);
        sim.key(at);
    }
    let end = sim.vsync(30);
    sim.run_until(end);
    assert_eq!(sim.frames.iter().filter(|f| !f.published).count(), 3);
    assert!(!sim.link.is_running(), "clean frames kept the link running");
    assert!(!sim.sched.wants_link());
}

#[test]
fn clean_attempts_do_not_cost_published_slots_under_1000_hz_input() {
    let mut sim = Sim::jittered(400, 31);
    let calls = Rc::new(Cell::new(0_u64));
    let counter = calls.clone();
    // Every other attempt is clean.
    sim.on_frame = Box::new(move |_| {
        counter.set(counter.get() + 1);
        (counter.get() % 2 == 1, ControlFlow::Break)
    });
    let (from, to) = (sim.vsync(20), sim.vsync(320));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    let end = sim.vsync(340);
    sim.run_until(end);
    let per_slot = sim.published_per_slot();
    for slot in 21..319 {
        assert_eq!(
            per_slot.get(&slot),
            Some(&1),
            "published frames in slot {slot}"
        );
    }
    assert!(per_slot.values().all(|n| *n == 1));
}
