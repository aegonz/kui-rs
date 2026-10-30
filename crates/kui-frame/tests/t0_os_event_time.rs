//! T0: input stamped with the OS event time. The host delivers an event
//! some time after the OS saw it, so its `received` instant can lie in the
//! slot before the one it is handled in. Such a pointer event gets none of
//! the exemptions that produce an event received in its own slot at once
//! (`Bypass`, the first event after a quiet slot, a slow cadence), and
//! produces no later than L(k) of the slot it is handled in: at once when
//! its successor, due one period after its stamp while the pointer has no
//! cadence, could not land before L(k); at L(k) when it could, which holds
//! once the stamp lies the stage estimate plus the latch reserve or more
//! before the slot. A key still produces at once.

mod common;

use std::time::{Duration, Instant};

use common::Sim;
use kui_frame::{LATCH_RESERVE, SchedulerEvent, latch_reserve};

const WORK: Duration = Duration::from_millis(1);
/// When the host delivers the event: 0.5 ms into slot `K`.
const DELIVERED_AFTER_VSYNC: Duration = Duration::from_micros(500);
/// A stamp 0.2 ms before V(K), 0.7 ms before its delivery: AppKit's
/// dispatch delay in the model (estimate).
const SHORTLY_BEFORE: Duration = Duration::from_micros(200);
/// A stamp 3 ms before V(K), 3.5 ms before its delivery: earlier than V(K)
/// less `WORK` and the latch reserve (2.8 ms here).
const WELL_BEFORE: Duration = Duration::from_millis(3);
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
fn a_pointer_event_stamped_well_before_its_slot_produces_at_the_latch() {
    let mut sim = warm_sim();
    let delivered = deliver_stamped_before_its_slot(&mut sim, WELL_BEFORE, true);
    sim.run_until(sim.vsync(K + 3));
    let frame = taking_frame(&sim, delivered);
    assert_eq!(
        frame.at,
        warm_latch(&sim, K),
        "its successor could land before L(k), so it waits there"
    );
    assert_eq!(sim.parks, 0);
}

#[test]
fn a_key_stamped_in_the_previous_slot_produces_at_once() {
    let mut sim = warm_sim();
    let delivered = deliver_stamped_before_its_slot(&mut sim, SHORTLY_BEFORE, false);
    sim.run_until(sim.vsync(K + 3));
    assert_eq!(taking_frame(&sim, delivered).at, delivered);
}
