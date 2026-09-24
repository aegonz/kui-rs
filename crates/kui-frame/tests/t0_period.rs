//! T0: mean produce period T ± 0.1 ms at c ∈ {1, 3, 6} ms under a jittered
//! link with late callbacks, skipped ticks and a mid-run period change.

mod common;

use std::time::{Duration, Instant};

use common::{Frame, Sim, T60, T120};
use kui_frame::{LinkScript, SchedulerConfig};

const TOLERANCE: Duration = Duration::from_micros(100);

fn mean_period(frames: &[Frame]) -> Duration {
    let first = frames.first().expect("frames").at;
    let last = frames.last().expect("frames").at;
    (last - first) / u32::try_from(frames.len() - 1).unwrap()
}

fn assert_one_frame_per_slot(sim: &Sim, slots: std::ops::Range<i64>) {
    let per_slot = sim.published_per_slot();
    for slot in slots {
        assert_eq!(
            per_slot.get(&slot),
            Some(&1),
            "published frames in slot {slot}"
        );
    }
}

fn run_animation(work: Duration, seed: u64) {
    let mut sim = Sim::jittered(1_200, seed);
    sim.work = work;
    sim.animate_forever();
    let end = sim.vsync(1_190);
    sim.run_until(end);
    let steady = sim.published_between(sim.vsync(20), sim.vsync(1_180));
    let mean = mean_period(&steady);
    assert!(
        mean.abs_diff(T120) <= TOLERANCE,
        "c = {work:?}: mean period {mean:?}, want {T120:?} ± {TOLERANCE:?}"
    );
    assert_one_frame_per_slot(&sim, 20..1_180);
    assert_eq!(sim.parks, 0);
}

#[test]
fn mean_period_is_t_at_1_ms_of_work() {
    run_animation(Duration::from_millis(1), 1);
}

#[test]
fn mean_period_is_t_at_3_ms_of_work() {
    run_animation(Duration::from_millis(3), 2);
}

#[test]
fn mean_period_is_t_at_6_ms_of_work() {
    run_animation(Duration::from_millis(6), 3);
}

#[test]
fn mean_period_follows_a_mid_run_switch_to_60_hz() {
    for (work, seed) in [(1, 4), (3, 5), (6, 6)] {
        let work = Duration::from_millis(work);
        let v0 = Instant::now() + Duration::from_millis(100);
        let script = LinkScript::jittered(v0, T120, 900, seed).with_period_change(450, T60);
        let mut sim = Sim::new(script, SchedulerConfig::for_period(T120));
        sim.work = work;
        sim.animate_forever();
        let end = sim.vsync(890);
        sim.run_until(end);
        let before = sim.published_between(sim.vsync(20), sim.vsync(440));
        let after = sim.published_between(sim.vsync(460), sim.vsync(880));
        let (fast, slow) = (mean_period(&before), mean_period(&after));
        assert!(
            fast.abs_diff(T120) <= TOLERANCE,
            "c = {work:?}: 120 Hz mean {fast:?}"
        );
        assert!(
            slow.abs_diff(T60) <= TOLERANCE,
            "c = {work:?}: 60 Hz mean {slow:?}"
        );
        assert_one_frame_per_slot(&sim, 20..440);
        assert_one_frame_per_slot(&sim, 460..880);
        assert_eq!(sim.sched.config().period, T60);
        assert_eq!(sim.parks, 0);
    }
}

#[test]
fn a_long_frame_skips_the_missed_slots_instead_of_queueing_them() {
    let mut sim = Sim::steady(200);
    sim.animate_forever();
    let before_51 = sim.vsync(51) - Duration::from_micros(1);
    sim.run_until(before_51);
    // The slot-51 frame costs 3.5 periods: it ends halfway through slot 54.
    sim.work = T120 * 7 / 2;
    let v51 = sim.vsync(51);
    sim.run_until(v51);
    sim.work = Duration::from_millis(1);
    let end = sim.vsync(100);
    sim.run_until(end);
    let per_slot = sim.published_per_slot();
    assert_eq!(per_slot.get(&51), Some(&1));
    assert_eq!(per_slot.get(&52), None, "a missed slot was queued");
    assert_eq!(per_slot.get(&53), None, "a missed slot was queued");
    for slot in 54..100 {
        assert_eq!(per_slot.get(&slot), Some(&1), "slot {slot}");
    }
    let resumed = sim.published_between(sim.vsync(54), sim.vsync(55));
    assert_eq!(
        resumed[0].at,
        sim.vsync(54) + T120 / 2,
        "resumes at once in the current slot"
    );
}
