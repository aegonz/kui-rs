//! T0: a link whose callbacks reach the host 0.6 to 0.74 of a period after
//! the vsync they report, inside the 0.50 to 0.74 that a CVDisplayLink's
//! measured on macOS 27, on a scheduler told so (`TickArrival::Late`).
//! Every frame starts at its vsync, one per slot, with FrameInfo on the
//! physical grid; a punctual link keeps its quarter-period tick grace.
//! Under pointer input the input rule keeps one frame per slot on the
//! grid, and input early in a free slot, before its tick, produces at once.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{
    ControlFlow, FrameKind, LATCH_RESERVE, LinkScript, LinkTick, SchedulerConfig, SchedulerEvent,
    TickArrival, latch_reserve,
};

/// 240 Hz.
const HZ_240: Duration = Duration::from_nanos(4_166_667);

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
                    native_period: T120,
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

/// A 240 Hz pointer over an animation, then a key and a pointer that moves
/// again after a rest, on a late link. The input rule reads slot starts and
/// L(k) = V(k+1) − (p95 + m + h + a), never the tick, so with each tick
/// 0.6 to 0.74 T late every frame still has its own slot: before the
/// pointer moves, and from the third slot after the one holding its last
/// event, the animation starts at its vsync; in the two slots between,
/// where the pointer still counts as active, and after a slot with 2 or
/// more receipts, the frame waits for L(k); elsewhere in the stream it
/// starts at its vsync, at L(k) or at a receipt. The key and the first
/// event after the rest each come an eighth of a period into a free slot,
/// before its tick, and produce at once in that slot.
#[test]
fn pointer_input_on_a_late_link_keeps_one_frame_per_slot_on_the_grid() {
    for phase_us in [300, 2_100, 5_000] {
        let name = format!("phase {phase_us} us");
        let mut sim = late_link(200, 37, 0);
        let stop = sim.vsync(150);
        sim.on_frame = Box::new(move |info| {
            let next = if info.begin < stop {
                ControlFlow::Continue
            } else {
                ControlFlow::Break
            };
            (true, next)
        });
        let (from, to) = (
            sim.vsync(60) + Duration::from_micros(phase_us),
            sim.vsync(120),
        );
        sim.pointer_stream(from, to, HZ_240);
        let receipts: Vec<Instant> = std::iter::successors(Some(from), |at| Some(*at + HZ_240))
            .take_while(|at| *at < to)
            .collect();
        assert_eq!(
            sim.physical_slot(*receipts.last().unwrap()),
            119,
            "{name}: last receipt"
        );
        let key = sim.vsync(151) + T120 / 8;
        sim.key(key);
        let resumed = sim.vsync(153) + T120 / 8;
        sim.pointer(resumed);
        sim.run_until(sim.vsync(190));

        for (at, k) in [(key, 151), (resumed, 153)] {
            let frame = sim.frames.iter().find(|f| f.at == at);
            let frame =
                frame.unwrap_or_else(|| panic!("{name}: no frame at the input in slot {k}"));
            assert_eq!(
                (frame.info.kind, frame.info.begin),
                (FrameKind::Input, sim.vsync(k)),
                "{name}: slot {k}"
            );
        }
        let reserve = sim.work + latch_reserve(LATCH_RESERVE);
        let receipts_in = |k: u64| {
            receipts
                .iter()
                .filter(|at| sim.physical_slot(**at) == i64::try_from(k).unwrap())
                .count()
        };
        let s = starts(&sim, 10, 180);
        let slots: Vec<u64> = s.iter().map(|(k, _)| *k).collect();
        let expected: Vec<u64> = (10..=151).chain([153]).collect();
        assert_eq!(slots, expected, "{name}: one frame per slot");
        for (k, into) in s {
            let at = sim.vsync(k) + into;
            let latch = sim.vsync(k + 1) - reserve;
            match k {
                151 | 153 => {}
                _ if !(60..122).contains(&k) => {
                    assert_eq!(into, Duration::ZERO, "{name}: slot {k} off its vsync");
                }
                120 | 121 => {
                    assert_eq!(
                        at, latch,
                        "{name}: slot {k} with the pointer active, not at L(k)"
                    );
                }
                _ if receipts_in(k - 1) >= 2 => {
                    assert_eq!(at, latch, "{name}: slot {k} after a fast slot, not at L(k)");
                }
                _ => assert!(
                    into == Duration::ZERO || at == latch || receipts.contains(&at),
                    "{name}: slot {k} started {into:?} after its vsync"
                ),
            }
        }
        assert_eq!(sim.parks, 0, "{name}");
    }
}
