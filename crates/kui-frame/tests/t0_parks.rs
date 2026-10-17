//! T0: 0 parks. With work pending in a visible window the scheduler always
//! answers `Produce` or a future `WaitUntil`, never `Idle` (HOST-15), and
//! every pending item is eventually produced.

mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::{Sim, T60, T120};
use kui_frame::{
    ActivityState, ControlFlow, LATCH_RESERVE, LinkScript, SchedulerConfig, SchedulerEvent,
    StageBudgets, latch_reserve,
};

/// SplitMix64 for the soak's event mix.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn scripted_soak(seed: u64) -> Sim {
    let mut sim = Sim::jittered(2_500, seed);
    sim.work = Duration::from_millis(2);
    let mut rng = Rng(seed);
    let mut at = sim.vsync(10);
    let stop = sim.vsync(2_300);
    let mut occluded = false;
    while at < stop {
        match rng.below(10) {
            0..=3 => {
                let burst = rng.below(40);
                for i in 0..burst {
                    sim.pointer(at + Duration::from_millis(i));
                }
            }
            4 => sim.key(at),
            5 | 6 => sim.content(at),
            7 => sim.at(at, SchedulerEvent::Geometry),
            8 => {
                occluded = !occluded;
                let state = ActivityState {
                    occluded,
                    ..ActivityState::ACTIVE
                };
                sim.activity(at, state);
            }
            _ => {}
        }
        at += Duration::from_micros(rng.below(60_000) + 200);
    }
    if occluded {
        sim.activity(stop, ActivityState::ACTIVE);
    }
    let frames = Rc::new(Cell::new(0_u64));
    let count = frames.clone();
    let mut flow_rng = Rng(seed ^ 0xA5A5);
    sim.on_frame = Box::new(move |info| {
        count.set(count.get() + 1);
        let flow = match flow_rng.below(6) {
            0 => ControlFlow::Continue,
            1 => ControlFlow::WaitUntil(info.target + Duration::from_millis(flow_rng.below(200))),
            _ => ControlFlow::Break,
        };
        (flow_rng.below(8) != 0, flow)
    });
    sim
}

#[test]
fn a_randomized_soak_never_parks_with_work_pending() {
    for seed in [41, 42, 43, 44] {
        let mut sim = scripted_soak(seed);
        let tail = sim.vsync(2_300);
        sim.run_until(tail);
        // Let the last registrations run out, then check nothing is left.
        sim.on_frame = Box::new(|_| (true, ControlFlow::Break));
        let end = sim.vsync(2_450);
        sim.run_until(end);
        assert_eq!(sim.parks, 0, "seed {seed}: parked with work pending");
        assert!(!sim.sched.has_pending(), "seed {seed}: work left pending");
        assert!(
            sim.published_per_slot().values().all(|n| *n == 1),
            "seed {seed}"
        );
    }
}

#[test]
fn a_sparse_feed_is_served_every_time_across_link_stops() {
    // HOST-15's shape: a 30 Hz feed lets the link stop between items.
    let mut sim = Sim::jittered(7_300, 45);
    let mut items: Vec<Instant> = Vec::new();
    let mut at = sim.vsync(10) + Duration::from_micros(700);
    while at < sim.vsync(7_200) {
        sim.content(at);
        items.push(at);
        at += Duration::from_micros(33_333);
    }
    let end = sim.vsync(7_250);
    sim.run_until(end);
    assert_eq!(sim.parks, 0);
    for item in items {
        let served = sim
            .frames
            .iter()
            .find(|f| f.at >= item)
            .expect("a frame after each item");
        assert!(
            served.at - item <= T120 + T120 / 4,
            "item at {item:?} waited {:?}",
            served.at - item
        );
    }
}

#[test]
fn demand_landing_on_a_wait_deadline_is_still_produced() {
    // At 60 Hz content waits for L(30) = V(31) − (S + m + h + a),
    // V(30) + 1,866,667 ns; a key lands exactly on that deadline. Content
    // arrives past the 250 µs jitter tolerance while the link is stopped.
    let v0 = Instant::now() + Duration::from_millis(100);
    let mut sim = Sim::new(
        LinkScript::steady(v0, T60, 200),
        SchedulerConfig::for_period(T60),
    );
    let seed = StageBudgets::for_period(T60, LATCH_RESERVE).serial();
    assert_eq!(sim.sched.budgets().serial(), seed);
    let latch = sim.vsync(31) - (seed + latch_reserve(LATCH_RESERVE));
    let content_at = sim.vsync(30) + Duration::from_micros(280);
    assert!(content_at < latch, "the content waits for L(30)");
    sim.content(content_at);
    sim.key(latch);
    let end = sim.vsync(40);
    sim.run_until(end);
    let frame = sim.frames.iter().find(|f| f.at >= content_at).unwrap();
    assert_eq!(frame.at, latch);
    assert_eq!(sim.parks, 0);
    assert!(!sim.sched.has_pending());
}
