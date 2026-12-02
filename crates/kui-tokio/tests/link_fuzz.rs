//! MT-2: random scripts against the supervisor, with the fakes of
//! `tests/link.rs` (first written by the PR's independent reviewer).
//! Each of 3,000 seeded scripts mixes items, epochs, beats, errors,
//! finishes, refusals, hangs, drains, a full inbox, wakes, wants, kicks,
//! restarts and paused time, over every mix of open, stale, dead and
//! connect timeouts. Checked after every step: no panic (the FIFO's
//! overflow assert, the debug asserts), the probe never reads a Live the
//! inbox did not take, nor a generation ahead of the newest state it took.
//! Checked at the end: R4 (no value ahead of the states before it) and
//! KA5 (every value under a `Live` of its generation).
//!
//! MT-3: half the scripts reopen a want make-before-break, and a send may
//! go to the stream connected before the newest (a switch's old stream),
//! a stop among them. The control: the scripts hold two streams at once
//! in hundreds of steps.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use common::{Ev, Knobs, Msg, Oops, Pipe, Plan, Rig, Wire, assert_ka5, panics_in, spec};
use kui_tokio::link::{Gen, Retry};

/// xorshift64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[usize::try_from(self.below(of.len() as u64)).expect("an index")]
    }
}

/// What went wrong over all scripts.
#[derive(Default, Debug)]
struct Tally {
    steps: u64,
    panics: Vec<(u64, Vec<String>)>,
    probe_live_untaken: Vec<u64>,
    probe_ahead: Vec<u64>,
    r4: Vec<u64>,
    ka5: Vec<u64>,
    /// Steps that ended with two streams held: a switch.
    two_streams: u64,
}

/// Queues the next connect's plan: refuse, hang, or a pipe (kept).
fn plan(rng: &mut Rng, wire: &Wire, plans: &mut Vec<Option<Pipe>>) {
    match rng.below(6) {
        0 => {
            wire.plan(Plan::Refuse);
            plans.push(None);
        }
        1 => {
            wire.plan(Plan::Hang);
            plans.push(None);
        }
        _ => plans.push(Some(wire.open())),
    }
}

fn script(seed: u64, tally: &mut Tally) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let wire = Wire::new();
    let mut plans: Vec<Option<Pipe>> = Vec::new();
    for _ in 0..4 {
        plan(&mut rng, &wire, &mut plans);
    }
    let limit = |rng: &mut Rng, secs: u64| rng.pick(&[None, Some(Duration::from_secs(secs))]);
    let mut spec = spec()
        .open_timeout(limit(&mut rng, 5))
        .stale_after(limit(&mut rng, 2))
        .dead_after(limit(&mut rng, 5));
    if rng.below(2) == 0 {
        spec = spec.connect_timeout(Some(Duration::from_secs(3)));
    }
    spec = spec.make_before_break(rng.below(2) == 0);
    let cap = rng.pick(&[2, 3, 4]);
    let knobs = Knobs {
        retry: |_, cx| {
            if cx.attempt() % 3 == 0 {
                Retry::Now
            } else {
                Retry::Backoff
            }
        },
        ..Knobs::default()
    };
    let mut rig = Rig::new(wire.clone(), spec, cap, knobs);
    let mut v = 0_u64;
    let panics = panics_in(|| {
        rig.settle();
        for _ in 0..50 {
            tally.steps += 1;
            if plans.len() < wire.connects() + 3 {
                plan(&mut rng, &wire, &mut plans);
            }
            let connected = |back: usize| {
                wire.connects()
                    .checked_sub(back)
                    .and_then(|i| plans.get(i).cloned().flatten())
            };
            // The newest stream, or the one before it (a switch's old).
            let pipe = connected(if rng.below(3) == 0 { 2 } else { 1 });
            match rng.below(16) {
                0..=4 => {
                    if let Some(pipe) = &pipe {
                        v += 1;
                        pipe.send(match rng.below(16) {
                            0 | 1 => Msg::Epoch(v),
                            2 | 3 => Msg::Beat,
                            4 => Msg::Bye(Retry::Stop(3)),
                            5 => Msg::Bye(Retry::Now),
                            _ => Msg::Data(v),
                        });
                    }
                }
                5 => {
                    if let Some(pipe) = &pipe {
                        if rng.below(2) == 0 {
                            pipe.fail(Oops(1));
                        } else {
                            pipe.finish();
                        }
                    }
                }
                6 | 7 => {
                    rig.drain_some(1);
                }
                8 => {
                    rig.drain();
                }
                9 => rig.fill(),
                10 => rig.link().woke(),
                11 => {
                    v += 1;
                    let _ = rig.link().set_want(v);
                }
                12 => rig.link().kick(),
                13 => rig.link().restart(),
                _ => rig.run(Duration::from_millis(rng.below(3_000))),
            }
            rig.settle();
            if let (Some(old), Some(new)) = (connected(2), connected(1))
                && !old.dropped()
                && !new.dropped()
            {
                tally.two_streams += 1;
            }
            let state = rig.state();
            let taken = rig.taken();
            if state.is_live() && !taken.contains(&state) {
                tally.probe_live_untaken.push(seed);
            }
            let newest = taken.iter().map(|s| s.generation()).max().unwrap_or(Gen(0));
            if state.generation() > newest {
                tally.probe_ahead.push(seed);
            }
        }
        rig.drain_all();
        rig.run(Duration::from_secs(1));
        rig.drain_all();
    });
    if !panics.is_empty() {
        tally.panics.push((seed, panics));
    }
    let mut desk = Gen(0);
    for ev in &rig.seen {
        match *ev {
            Ev::State(state) => desk = desk.max(state.generation()),
            Ev::Data { generation, .. } if generation > desk => {
                tally.r4.push(seed);
                break;
            }
            _ => {}
        }
    }
    if catch_unwind(AssertUnwindSafe(|| assert_ka5(&rig.seen))).is_err() {
        tally.ka5.push(seed);
    }
}

#[test]
fn three_thousand_random_scripts_keep_every_rule() {
    let mut tally = Tally::default();
    for seed in 1..=3_000 {
        script(seed, &mut tally);
    }
    assert!(tally.steps >= 150_000);
    println!(
        "{} steps, {} with two streams",
        tally.steps, tally.two_streams
    );
    assert!(tally.two_streams > 500, "switches: {}", tally.two_streams);
    assert!(
        tally.panics.is_empty()
            && tally.probe_live_untaken.is_empty()
            && tally.probe_ahead.is_empty()
            && tally.r4.is_empty()
            && tally.ka5.is_empty(),
        "broken by seeds: {tally:#?}"
    );
}
