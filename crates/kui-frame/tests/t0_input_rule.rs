//! T0: the V1-D09 input rule. The first pointer event after a quiet slot
//! produces at once; while the pointer is hot the slot's one frame waits
//! for L(k) = V(k+1) − (p95(u+h+r+g) + m); key input is immediate;
//! content-only demand produces at L(k); input frames never pipeline.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T60};
use kui_frame::{FrameKind, InputRule, LATCH_RESERVE, LinkScript, SchedulerConfig};

const WORK: Duration = Duration::from_millis(1);

/// L(k) once the estimator holds `WORK` (reported as u; h = r = g = 0).
fn warm_latch(sim: &Sim, k: u64) -> Instant {
    sim.vsync(k + 1) - (WORK + LATCH_RESERVE)
}

fn frame_in(sim: &Sim, slot: u64) -> common::Frame {
    let slot = i64::try_from(slot).unwrap();
    let frames: Vec<_> = sim
        .frames
        .iter()
        .filter(|f| f.published && sim.physical_slot(f.at) == slot)
        .copied()
        .collect();
    assert_eq!(frames.len(), 1, "published frames in slot {slot}");
    frames[0]
}

#[test]
fn the_first_pointer_event_after_a_quiet_slot_produces_at_once() {
    let mut sim = Sim::steady(100);
    sim.work = WORK;
    // A stream hot through slot 18 warms the estimate, so L(20) lies well
    // past the event below; slot 19 stays quiet.
    let (from, to) = (sim.vsync(2), sim.vsync(19));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    let at = sim.vsync(20) + Duration::from_micros(2_345);
    assert!(at < warm_latch(&sim, 20));
    sim.pointer(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    let frame = frame_in(&sim, 20);
    assert_eq!(frame.at, at);
    assert_eq!(frame.info.kind, FrameKind::Input);
}

#[test]
fn a_hot_pointer_produces_once_per_slot_at_the_latch_point() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    let (from, to) = (sim.vsync(20), sim.vsync(220));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    let end = sim.vsync(240);
    sim.run_until(end);
    // After 8 published frames the estimate is WORK; from then on every
    // slot's frame is produced exactly at L(k).
    for k in 40..219 {
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, warm_latch(&sim, k), "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Input);
        assert_eq!(frame.info.target, sim.vsync(k + 1));
    }
}

#[test]
fn a_hot_pointer_event_after_the_latch_point_produces_at_once() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    // One event per slot at V(k) + 7 ms: past L(k) = V(k) + 5.833 ms.
    for k in 20..220 {
        let at = sim.vsync(k) + Duration::from_millis(7);
        sim.pointer(at);
    }
    let end = sim.vsync(240);
    sim.run_until(end);
    for k in 40..220 {
        assert_eq!(
            frame_in(&sim, k).at,
            sim.vsync(k) + Duration::from_millis(7),
            "slot {k}"
        );
    }
}

#[test]
fn a_hot_pointer_event_before_the_latch_point_waits_for_it() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    for k in 20..220 {
        let at = sim.vsync(k) + Duration::from_millis(2);
        sim.pointer(at);
    }
    let end = sim.vsync(240);
    sim.run_until(end);
    for k in 40..220 {
        assert_eq!(frame_in(&sim, k).at, warm_latch(&sim, k), "slot {k}");
    }
}

#[test]
fn the_bypass_rule_produces_at_the_start_of_every_slot() {
    let mut sim = Sim::steady(300);
    sim.sched.set_input_rule(InputRule::Bypass);
    assert_eq!(sim.sched.input_rule(), InputRule::Bypass);
    sim.work = WORK;
    let (from, to) = (sim.vsync(20) + Duration::from_micros(500), sim.vsync(220));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    let end = sim.vsync(240);
    sim.run_until(end);
    // The first event (quiet) produces at once; every later slot's frame
    // takes the input queued since the previous frame at its tick, instead
    // of waiting for L(k).
    assert_eq!(frame_in(&sim, 20).at, from);
    for k in 21..219 {
        assert_eq!(frame_in(&sim, k).at, sim.vsync(k), "slot {k}");
    }
    assert!(sim.published_per_slot().values().all(|n| *n == 1));
}

#[test]
fn key_input_is_immediate_even_while_the_pointer_is_hot() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    let (from, to) = (sim.vsync(20), sim.vsync(120));
    sim.pointer_stream(from, to, Duration::from_millis(3));
    let key_at = sim.vsync(80) + Duration::from_micros(100);
    sim.key(key_at);
    let end = sim.vsync(140);
    sim.run_until(end);
    assert_eq!(frame_in(&sim, 80).at, key_at);
}

#[test]
fn a_frame_with_input_and_content_pending_is_an_input_frame() {
    // Kind priority: Initial, Resize, Input, Content, Animation.
    let mut sim = Sim::steady(100);
    let at = sim.vsync(20) + Duration::from_micros(300);
    sim.content(at);
    sim.key(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    let frame = frame_in(&sim, 20);
    assert_eq!(frame.at, at);
    assert_eq!(frame.info.kind, FrameKind::Input);
}

#[test]
fn content_only_demand_produces_at_the_latch_point() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    for k in 20..120 {
        let at = sim.vsync(k) + Duration::from_micros(250);
        sim.content(at);
    }
    let end = sim.vsync(140);
    sim.run_until(end);
    for k in 40..120 {
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, warm_latch(&sim, k), "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Content);
    }
}

#[test]
fn before_any_sample_the_latch_point_is_seeded_from_the_period_budget() {
    // 120 Hz: seed 6.5 ms + m 1.5 ms leaves V(k) + 0.333 ms. The link is
    // stopped here, so the content arrives past the 250 µs jitter tolerance
    // to be sure slot 20 is the current slot.
    let mut sim = Sim::steady(100);
    let at = sim.vsync(20) + Duration::from_micros(300);
    sim.content(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    assert_eq!(
        frame_in(&sim, 20).at,
        sim.vsync(20) + Duration::from_nanos(333_333)
    );

    // 60 Hz: every budget doubles (seed 13 ms) but m does not: L = V(k) + 2.167 ms.
    let v0 = Instant::now() + Duration::from_millis(100);
    let mut sim = Sim::new(
        LinkScript::steady(v0, T60, 100),
        SchedulerConfig::for_period(T60),
    );
    let at = sim.vsync(20) + Duration::from_micros(300);
    sim.content(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    let seed = sim.sched.budgets().serial();
    assert_eq!(
        frame_in(&sim, 20).at,
        sim.vsync(21) - (seed + LATCH_RESERVE)
    );
    assert!(sim.sched.serial_estimate() > Duration::from_millis(12));
}
