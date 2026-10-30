//! T0: input stamped with the OS event time. The host delivers an event
//! some time after the OS saw it, so its `received` instant can lie in the
//! slot before the one it is handled in, or earlier. A pointer event
//! stamped in a free previous slot counts as in its own slot and gets the
//! exemptions its receipt would have given it (`Bypass`, the first event
//! after a quiet slot, a slow cadence): it produces at delivery where its
//! receipt did. One stamped in a slot another frame took waits for its
//! successor as any such event does, at most until L(k) of the slot it is
//! handled in, even where its receipt would have produced earlier in that
//! slot. One stamped before a free previous slot keeps its successor
//! window's lower bound, so with no cadence known it produces at delivery.
//! A pointer at the refresh rate whose OS times precede each vsync does not
//! lock one slot behind after a key takes a slot: the frame its event rides
//! waits for the successor, which is stamped before that frame's slot but
//! delivered in it. A key still produces at once.

mod common;

use std::time::{Duration, Instant};

use common::Sim;
use kui_frame::{InputRule, LATCH_RESERVE, SchedulerEvent, latch_reserve};

const WORK: Duration = Duration::from_millis(1);
/// When the host delivers the event: 0.5 ms into slot `K`.
const DELIVERED_AFTER_VSYNC: Duration = Duration::from_micros(500);
/// A stamp 0.2 ms before V(K), 0.7 ms before its delivery.
const SHORTLY_BEFORE: Duration = Duration::from_micros(200);
/// AppKit's dispatch delay in the model (estimate).
const DISPATCH_DELAY: Duration = Duration::from_micros(700);
/// A stamp 3 ms before V(K), 3.5 ms before its delivery: earlier than V(K)
/// less `WORK` and the latch reserve (2.8 ms here), so a successor due one
/// period after it could land before L(K).
const WELL_BEFORE: Duration = Duration::from_millis(3);
/// A stamp 9.5 ms before V(K), before V(K - 1): the main thread stalled
/// for more than a period before it delivered the event.
const STALLED: Duration = Duration::from_micros(9_500);
const K: u64 = 40;

/// A 120 Hz host whose stage estimator holds `WORK` (keys in slots 1-16,
/// as `t0_input_rule.rs` warms it), quiet from slot 17 on.
fn warm_sim() -> Sim {
    let mut sim = Sim::steady(80);
    sim.work = WORK;
    for k in 1..=16 {
        sim.key(sim.vsync(k) + Duration::from_millis(1));
    }
    sim
}

/// L(k) once the estimator holds `WORK` (as in `t0_input_rule.rs`).
fn warm_latch(sim: &Sim, k: u64) -> Instant {
    sim.vsync(k + 1) - (WORK + latch_reserve(LATCH_RESERVE))
}

/// Deliver at `V(K) + 0.5 ms` an input the OS saw `before` V(K).
fn deliver_stamped_before_its_slot(sim: &mut Sim, before: Duration, pointer: bool) -> Instant {
    let delivered = sim.vsync(K) + DELIVERED_AFTER_VSYNC;
    sim.at(
        delivered,
        SchedulerEvent::Input {
            received: sim.vsync(K) - before,
            pointer,
        },
    );
    delivered
}

fn taking_frame(sim: &Sim, delivered: Instant) -> common::Frame {
    *sim.frames
        .iter()
        .find(|f| f.published && f.at >= delivered)
        .expect("a frame takes the event")
}

/// The one published frame produced in physical slot `slot`.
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
fn a_pointer_event_stamped_in_the_previous_slot_produces_by_the_latch() {
    let mut sim = warm_sim();
    let delivered = deliver_stamped_before_its_slot(&mut sim, SHORTLY_BEFORE, true);
    sim.run_until(sim.vsync(K + 3));
    let frame = taking_frame(&sim, delivered);
    let latch = warm_latch(&sim, K);
    assert!(
        frame.at <= latch,
        "produced at {:?}, after L(k) {latch:?}",
        frame.at
    );
    assert_eq!(sim.parks, 0);
}

#[test]
fn a_pointer_event_stamped_well_before_its_slot_produces_at_delivery() {
    let mut sim = warm_sim();
    let delivered = deliver_stamped_before_its_slot(&mut sim, WELL_BEFORE, true);
    sim.run_until(sim.vsync(K + 3));
    assert_eq!(
        taking_frame(&sim, delivered).at,
        delivered,
        "no frame took slot K - 1, so the first event after the quiet slot \
         produces at once, as it did when stamped with its receipt"
    );
    assert_eq!(sim.parks, 0);
}

#[test]
fn a_pointer_event_stamped_in_a_slot_another_frame_took_waits_for_the_latch() {
    let mut sim = warm_sim();
    let key = sim.vsync(K - 1) + DELIVERED_AFTER_VSYNC;
    sim.key(key);
    // The OS sees the pointer after the key's frame, and the host delivers
    // it before V(K).
    let os_at = sim.vsync(K) - WELL_BEFORE;
    let delivered = os_at + DISPATCH_DELAY;
    sim.at(
        delivered,
        SchedulerEvent::Input {
            received: os_at,
            pointer: true,
        },
    );
    sim.run_until(sim.vsync(K + 3));
    let key_frame = taking_frame(&sim, key);
    assert_eq!(key_frame.at, key, "the key takes slot K - 1 at once");
    assert!(key_frame.at + WORK <= os_at && delivered < sim.vsync(K));
    let latch = warm_latch(&sim, K);
    assert_eq!(
        taking_frame(&sim, delivered).at,
        latch,
        "its slot was taken and its successor could land before L(k), so it waits there"
    );
    let produced: Vec<Instant> = sim
        .published_between(key, sim.vsync(K + 1))
        .iter()
        .map(|f| f.at)
        .collect();
    assert_eq!(produced, [key, latch], "one frame in each slot");
    assert_eq!(sim.parks, 0);
}

#[test]
fn a_pointer_event_stamped_before_a_free_previous_slot_produces_at_delivery() {
    // The OS saw the pointer before slot K - 1, which no frame took, and
    // the host delivers it in slot K. It was not delivered into a slot
    // another frame took, so its successor's window keeps its lower bound
    // and the frame produces at delivery, as it did when stamped with its
    // receipt.
    let mut sim = warm_sim();
    let delivered = deliver_stamped_before_its_slot(&mut sim, STALLED, true);
    sim.run_until(sim.vsync(K + 3));
    assert_eq!(taking_frame(&sim, delivered).at, delivered);
    assert_eq!(sim.parks, 0);
}

#[test]
fn a_pointer_stamped_before_each_vsync_does_not_lock_one_slot_behind() {
    // A pointer at the refresh rate whose OS times fall 0.2 ms before each
    // vsync, delivered 0.5 ms after it. A key takes slot 30 before that
    // slot's event arrives, so the event rides slot 31's frame. Its
    // successor is stamped before V(31) but delivered after it: taken at
    // slot 31's start, the frame would leave that event to ride slot 32's
    // start, and so on, every later event one slot late.
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        let mut sim = Sim::steady(300);
        sim.sched.set_input_rule(rule);
        sim.work = WORK;
        for k in 20..120 {
            let delivered = sim.vsync(k) + DELIVERED_AFTER_VSYNC;
            sim.at(
                delivered,
                SchedulerEvent::Input {
                    received: delivered - DISPATCH_DELAY,
                    pointer: true,
                },
            );
        }
        let key = sim.vsync(30) + Duration::from_micros(100);
        sim.key(key);
        sim.run_until(sim.vsync(140));
        assert_eq!(frame_in(&sim, 30).at, key, "{rule:?}");
        for k in 31..120 {
            let frame = frame_in(&sim, k);
            assert_eq!(
                frame.at,
                sim.vsync(k) + DELIVERED_AFTER_VSYNC,
                "{rule:?}, slot {k}"
            );
            assert_eq!(frame.info.target, sim.vsync(k + 1), "{rule:?}, slot {k}");
        }
    }
}

#[test]
fn a_key_stamped_in_the_previous_slot_produces_at_once() {
    let mut sim = warm_sim();
    let delivered = deliver_stamped_before_its_slot(&mut sim, SHORTLY_BEFORE, false);
    sim.run_until(sim.vsync(K + 3));
    assert_eq!(taking_frame(&sim, delivered).at, delivered);
}
