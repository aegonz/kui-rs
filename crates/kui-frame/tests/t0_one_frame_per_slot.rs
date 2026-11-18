//! T0: one frame per slot under 1000 Hz pointer input, alone and mixed
//! with an endless animation and a content feed.

mod common;

use std::time::Duration;

use common::Sim;
use kui_frame::FrameKind;

const HZ_1000: Duration = Duration::from_millis(1);

fn assert_one_per_slot(sim: &Sim, from: u64, to: u64) {
    let per_slot = sim.published_per_slot();
    for slot in from..to {
        let slot = i64::try_from(slot).unwrap();
        assert_eq!(
            per_slot.get(&slot),
            Some(&1),
            "published frames in slot {slot}"
        );
    }
    assert!(per_slot.values().all(|n| *n == 1), "a slot published twice");
}

#[test]
fn pointer_at_1000_hz_produces_exactly_one_frame_per_slot() {
    for (work_ms, seed) in [(1, 21), (3, 22), (6, 23)] {
        let mut sim = Sim::jittered(700, seed);
        sim.work = Duration::from_millis(work_ms);
        let (from, to) = (sim.vsync(20), sim.vsync(620));
        sim.pointer_stream(from, to, HZ_1000);
        let end = sim.vsync(640);
        sim.run_until(end);
        assert_one_per_slot(&sim, 21, 619);
        let stream = sim.published_between(sim.vsync(21), sim.vsync(619));
        assert!(stream.iter().all(|f| f.info.kind == FrameKind::Input));
        assert!(
            stream
                .iter()
                .all(|f| f.info.target - f.info.begin == f.info.period),
            "an input frame targeted past the next refresh"
        );
        assert_eq!(sim.parks, 0);
    }
}

#[test]
fn pointer_animation_and_content_together_still_share_one_frame_per_slot() {
    let mut sim = Sim::jittered(700, 24);
    sim.work = Duration::from_millis(3);
    sim.animate_forever();
    let (from, to) = (sim.vsync(20), sim.vsync(620));
    sim.pointer_stream(from, to, HZ_1000);
    let mut at = from + Duration::from_micros(137);
    while at < to {
        sim.content(at);
        at += Duration::from_micros(2_900);
    }
    let end = sim.vsync(640);
    sim.run_until(end);
    assert_one_per_slot(&sim, 21, 639);
    assert_eq!(sim.parks, 0);
}
