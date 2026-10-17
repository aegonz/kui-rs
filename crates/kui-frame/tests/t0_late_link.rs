//! T0: a link whose callbacks reach the host 0.6 to 0.74 of a period after
//! the vsync they report, inside the 0.50 to 0.74 that a CVDisplayLink's
//! measured on macOS 27, on a scheduler told so (`TickArrival::Late`).
//! Every frame starts at its vsync, one per slot, with FrameInfo on the
//! physical grid; a punctual link keeps its quarter-period tick grace.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{LinkScript, LinkTick, SchedulerConfig, SchedulerEvent, TickArrival};

fn late_link(vsyncs: u64, seed: u64, skip_every: u64) -> Sim {
    let v0 = Instant::now() + Duration::from_millis(100);
    let script = LinkScript {
        max_callback_delay: T120 * 14 / 100,
        late_every: 1,
        late_by: T120 * 6 / 10,
        skip_every,
        seed,
        ..LinkScript::steady(v0, T120, vsyncs)
    };
    let mut sim = Sim::new(script, SchedulerConfig::for_period(T120));
    sim.sched.set_tick_arrival(TickArrival::Late);
    sim
}

fn punctual_link(vsyncs: u64, seed: u64, skip_every: u64) -> Sim {
    let v0 = Instant::now() + Duration::from_millis(100);
    let script = LinkScript {
        max_callback_delay: Duration::from_micros(60),
        skip_every,
        seed,
        ..LinkScript::steady(v0, T120, vsyncs)
    };
    Sim::new(script, SchedulerConfig::for_period(T120))
}

/// Each published frame in [V(from), V(to)): (physical slot, start after
/// its vsync), with `begin` and `target` checked against the grid.
fn starts(sim: &Sim, from: u64, to: u64) -> Vec<(u64, Duration)> {
    sim.published_between(sim.vsync(from), sim.vsync(to))
        .iter()
        .map(|f| {
            let k = u64::try_from(sim.physical_slot(f.at)).unwrap();
            assert_eq!(f.info.begin, sim.vsync(k), "slot {k}: begin off the grid");
            assert_eq!(
                f.info.target,
                sim.vsync(k + 1),
                "slot {k}: target off the grid"
            );
            (k, f.at - sim.vsync(k))
        })
        .collect()
}

fn assert_on_vsync(name: &str, starts: &[(u64, Duration)]) {
    assert_eq!(starts.len(), 360, "{name}: one frame per slot");
    for (k, into) in starts {
        assert_eq!(
            *into,
            Duration::ZERO,
            "{name}: slot {k} started {into:?} after its vsync"
        );
    }
}

#[test]
fn a_late_link_starts_every_frame_at_its_vsync() {
    for seed in [31, 32, 33] {
        let mut sim = late_link(400, seed, 0);
        sim.animate_forever();
        sim.run_until(sim.vsync(380));
        assert_on_vsync(&format!("seed {seed}"), &starts(&sim, 10, 370));
        assert_eq!(sim.parks, 0);
    }
}

#[test]
fn a_late_link_that_skips_callbacks_still_starts_every_frame_at_its_vsync() {
    let mut sim = late_link(400, 34, 7);
    sim.animate_forever();
    sim.run_until(sim.vsync(380));
    assert_on_vsync("skip 7", &starts(&sim, 10, 370));
}

/// The hardware shape of a late CoreVideo wake: the callback for V(k) wakes
/// at V(k+1) + x·T, is stamped there and reports V(k+1); the next callback,
/// on time, repeats V(k+1) and is dropped. The UI work is short, so the
/// late tick reaches the scheduler at once, just after V(k+1).
#[test]
fn a_late_wake_labelled_with_the_next_vsync_moves_no_start() {
    for x in [4_u32, 20, 100, 240, 400] {
        let mut sim = late_link(400, 36, 40);
        sim.work = Duration::from_micros(20);
        for k in (39..399).step_by(40) {
            let label = sim.vsync(k + 1);
            sim.at(
                label + T120 * x / 1000,
                SchedulerEvent::Link(LinkTick {
                    timestamp: label,
                    target: sim.vsync(k + 2),
                    period: T120,
                }),
            );
        }
        sim.animate_forever();
        sim.run_until(sim.vsync(380));
        assert_on_vsync(&format!("late wake +{x}/1000 T"), &starts(&sim, 10, 370));
    }
}

#[test]
fn a_punctual_link_keeps_the_tick_grace_for_a_skipped_callback() {
    let mut sim = punctual_link(400, 35, 7);
    sim.animate_forever();
    sim.run_until(sim.vsync(380));
    let s = starts(&sim, 10, 370);
    assert_eq!(s.len(), 360, "one frame per slot");
    for (k, into) in s {
        if (k + 1) % 7 == 0 {
            assert_eq!(into, T120 / 4, "skipped vsync {k}: entered after the grace");
        } else {
            assert!(
                into <= Duration::from_micros(60),
                "slot {k} started {into:?} after its vsync"
            );
        }
    }
}
