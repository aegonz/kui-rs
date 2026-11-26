//! T0: a link whose callbacks reach the host just after the vsync they
//! report, as the view link's do (p50 0.055 ms). Every frame starts at its
//! tick, one per slot, with FrameInfo on the physical grid; a slot whose
//! callback was skipped starts a quarter period after its vsync (the tick
//! grace).

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{LinkScript, SchedulerConfig};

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
