//! loom models of the link probe's wake handling (F-599; MT-D1 §3.1, §3.2):
//! the UI end's `Probe::woke`, the supervisor's word stores and its
//! `Probe::answer`, and the probe's reads, under every interleaving up to
//! the preemption bound, including the older stores a load may read. What
//! they hold: once `Link::woke` has returned, neither the waking thread nor
//! a thread ordered after it (a press handled elsewhere) reads a Live word
//! of the woken generation or a `last_rx` read before the wake; and a wake
//! answered while Closed leaves no `Stale(Woke)` behind once a restart
//! opens the link again. loom's limits (its README): `SeqCst` is treated as
//! `AcqRel`, and load buffering is not explored. The probe uses no `SeqCst`
//! and no fence.
//!
//! The crate compiles only under `cfg(loom)`; the normal test build sees an
//! empty file. It includes `src/sync.rs`, `src/link/state.rs` and
//! `src/link/probe.rs` by path, so in this crate `cfg(all(test, loom))`
//! holds and the shim hands the shipped probe loom's atomics and `Arc`.
//! From the workspace root, at the gate's bound:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-tokio --test loom_probe
//! ```
//!
//! The supervisor's side is the order `supervisor.rs` keeps, written out
//! here: each round takes the control before it reads (`poll_control`); a
//! wake feeds the machine (the stream drops and the word is stored), then
//! `Probe::answer`; a delivered item stores `last_rx`, then the word the
//! sink took. That order is the supervisor's own and is held by its runtime
//! tests (`tests/link.rs`, test 13: `a_woken_probe_never_reads_the_woken_
//! generation` and `a_wake_while_closed_is_answered_and_a_restart_reaches_
//! live`); which word the machine stores at a wake is the machine's, tested
//! in MT-1. The control is one atomic here, stored `Release` and loaded
//! `Acquire`: the `Newest` slot the link sends it through gives that edge,
//! and its own models are in `tests/loom_outbox.rs`.
//!
//! Each mutant puts one bug into the probe's source, and the models must
//! fail on every one. Add `--cfg loom_mutant="<name>"` to `RUSTFLAGS`, quoted
//! as `RUSTFLAGS='--cfg loom --cfg loom_mutant="probe_word_from_ui"'`:
//! - `probe_word_from_ui`: the UI end stores `Stale(Woke)` over the word and
//!   clears `last_rx` itself, racing the supervisor's stores, so the
//!   supervisor's Live store of an item read before the wake can land after
//!   it.
//! - `probe_ack_skips_closed`: the answer stores no ack while the word reads
//!   Closed, so a restart reads `Stale(Woke)` until the next wake.
//! - `probe_relaxed_ack`: the ack is stored `Relaxed`, so a reader that
//!   loads it need not see the word's store and `last_rx`'s clear before
//!   it.
//! - `probe_ack_before_clear`: the answer acks before `last_rx` clears.
//! - `probe_word_before_ack`: `state()` loads the word before the ack, so
//!   an ack seen after it vouches for a word read before it.
//! - `probe_rx_before_ack`: `last_rx()` loads `last_rx` before the ack, the
//!   same.
//!
//! Beside the mutants, each model asserts that the outcomes it exists for
//! were each read in some interleaving ([`outcomes`]): a model whose reads
//! never meet the race would pass every mutant of it.

#![cfg(loom)]

// The probe's own source, compiled into this crate against loom. Not every
// item is used here; the library build checks dead code.
#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code)]
#[path = "../src/link/state.rs"]
mod state;

#[allow(dead_code)]
#[path = "../src/link/probe.rs"]
mod probe;

use std::cell::Cell;
use std::time::{Duration, Instant};

use loom::sync::Arc;
use loom::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use loom::thread;
use probe::Probe;
use state::{Gen, Phase, State, Why};

/// The generation the wake finds; the reconnect's is 2.
const WOKEN: Gen = Gen(1);

/// A Live word of `generation`.
const fn live(generation: Gen) -> State {
    State::new(Phase::Live, Why::None, 0, generation)
}

/// The word the machine stores at a wake of a Live or Stale link.
const ANSWERED: State = State::new(Phase::Reconnecting, Why::Woke, 0, WOKEN);

/// What a read can see, counted per test.
#[derive(Clone, Copy, Debug)]
enum Seen {
    /// `Stale(Woke)`: the wake not answered yet.
    Pending,
    /// The answer's word.
    Answered,
    /// The reconnect's Live word, at generation 2.
    Reconnected,
    /// Closed: a wake is not shown.
    Closed,
    /// The restart's `Connecting(Asked)`.
    Restarted,
}

/// The outcomes the reads saw, per test: loom runs a model's threads as
/// coroutines on the test's own thread, so a thread-local count is the
/// test's alone, and loom does not see it.
mod outcomes {
    use super::{Cell, Seen};

    const OUTCOMES: usize = 5;

    thread_local! {
        static COUNTS: Cell<[u64; OUTCOMES]> = const { Cell::new([0; OUTCOMES]) };
    }

    pub(crate) fn count(seen: Seen) {
        COUNTS.with(|counts| {
            let mut all = counts.get();
            all[seen as usize] += 1;
            counts.set(all);
        });
    }

    /// Forget the counts (each test starts with this).
    pub(crate) fn reset() {
        COUNTS.with(|counts| counts.set([0; OUTCOMES]));
    }

    /// Assert every outcome in `outcomes` was read in some interleaving.
    #[track_caller]
    pub(crate) fn assert_all(outcomes: &[Seen]) {
        let all = COUNTS.with(Cell::get);
        let missed: Vec<_> = outcomes
            .iter()
            .filter(|seen| all[**seen as usize] == 0)
            .collect();
        assert!(missed.is_empty(), "never read: {missed:?} (counts {all:?})");
        // The reads per outcome, for the run's record (`--nocapture`).
        println!("outcomes read: {all:?}");
    }
}

/// `src/sync.rs` counts the outbox's race branches through
/// `crate::reached`; the probe takes none of them.
mod reached {
    pub(crate) const fn count(_: crate::sync::Branch) {}
}

/// The read time `us` microseconds past `base`: 1 and 2 were read before
/// the wake, 3 after it.
fn at(base: Instant, us: u64) -> Instant {
    base + Duration::from_micros(us)
}

/// A read after the wake: no Live word of the woken generation and no
/// `last_rx` read before the wake. Counts what it saw.
#[track_caller]
fn after_the_wake(base: Instant, state: State, last_rx: Option<Instant>) {
    assert!(
        !(state.is_live() && state.generation() == WOKEN),
        "a Live word of the woken generation after the wake: {state:?}"
    );
    assert!(
        last_rx.is_none() || last_rx == Some(at(base, 3)),
        "a last_rx from before the wake: {last_rx:?} ({state:?})"
    );
    let seen = match (state.phase(), state.why()) {
        (Phase::Stale, Why::Woke) => Seen::Pending,
        (Phase::Reconnecting, Why::Woke) => Seen::Answered,
        (Phase::Live, _) => Seen::Reconnected,
        (Phase::Closed, _) => Seen::Closed,
        (Phase::Connecting, Why::Asked) => Seen::Restarted,
        _ => panic!("a word no step of the model stores: {state:?}"),
    };
    outcomes::count(seen);
}

/// `Link::woke`: the probe's counter, then the control.
fn wake(probe: &Probe, control: &AtomicU32) {
    probe.woke(1);
    control.store(1, Ordering::Release);
}

/// The supervisor's rounds until it answers the wake (or, with `once`,
/// after one look at the control): the control first; with no wake, one
/// more item if `item` (`last_rx`, then the Live word the sink took), else
/// nothing to do. The answer: `word` stored when the machine stores one
/// (not while Closed), then `Probe::answer`. A model with two threads that
/// wait uses `once` for this one: two spinning threads pass loom's branch
/// limit.
fn answer_the_wake(
    probe: &Probe,
    control: &AtomicU32,
    mut item: Option<Instant>,
    word: Option<State>,
    once: bool,
) {
    loop {
        let woke = control.load(Ordering::Acquire);
        if woke != 0 {
            if let Some(word) = word {
                probe.store_word(word);
            }
            probe.answer(woke);
            return;
        }
        match item.take() {
            Some(read) => {
                probe.store_last_rx(read);
                probe.store_word(live(WOKEN));
            }
            None if once => return,
            None => thread::yield_now(),
        }
    }
}

/// The waking end reads nothing from before the wake on the line after
/// `woke()`, while the supervisor delivers an item read before the wake (a
/// Stale link going Live), answers the wake and reconnects.
#[test]
fn the_waking_end_reads_no_woken_data() {
    outcomes::reset();
    loom::model(|| {
        let base = Instant::now();
        let probe = Probe::new(base);
        // A quiet market: Stale(Silent), its last item read at 1 µs, one
        // more item on the stream.
        probe.store_last_rx(at(base, 1));
        probe.store_word(State::new(Phase::Stale, Why::Silent, 0, WOKEN));
        let control = Arc::new(AtomicU32::new(0));
        let supervisor = {
            let (probe, control) = (probe.clone(), Arc::clone(&control));
            thread::spawn(move || {
                answer_the_wake(&probe, &control, Some(at(base, 2)), Some(ANSWERED), false);
                // The reconnect: Live at generation 2, then its item.
                probe.store_word(live(Gen(2)));
                probe.store_last_rx(at(base, 3));
            })
        };
        wake(&probe, &control);
        after_the_wake(base, probe.state(), probe.last_rx());
        supervisor.join().expect("the supervisor");
    });
    outcomes::assert_all(&[Seen::Pending, Seen::Answered, Seen::Reconnected]);
}

/// A thread ordered after `woke()` returned (a press handled elsewhere)
/// reads nothing from before the wake, while the supervisor answers it.
#[test]
fn a_reader_after_the_wake_reads_no_woken_data() {
    outcomes::reset();
    loom::model(|| {
        let base = Instant::now();
        let probe = Probe::new(base);
        probe.store_last_rx(at(base, 1));
        probe.store_word(live(WOKEN));
        let control = Arc::new(AtomicU32::new(0));
        let woken = Arc::new(AtomicBool::new(false));
        let supervisor = {
            let (probe, control) = (probe.clone(), Arc::clone(&control));
            thread::spawn(move || answer_the_wake(&probe, &control, None, Some(ANSWERED), true))
        };
        let reader = {
            let (probe, woken) = (probe.clone(), Arc::clone(&woken));
            thread::spawn(move || {
                // Ordered after `woke()` only when it sees the flag.
                if woken.load(Ordering::Acquire) {
                    after_the_wake(base, probe.state(), probe.last_rx());
                }
            })
        };
        wake(&probe, &control);
        woken.store(true, Ordering::Release);
        supervisor.join().expect("the supervisor");
        reader.join().expect("the reader");
    });
    outcomes::assert_all(&[Seen::Pending, Seen::Answered]);
}

/// A wake while Closed: the reads show Closed and no `last_rx`, the
/// supervisor answers it with no word of its own, and once a restart opens
/// the link again the probe reads the restart's word, not `Stale(Woke)`.
#[test]
fn a_wake_while_closed_is_answered() {
    outcomes::reset();
    loom::model(|| {
        let base = Instant::now();
        let probe = Probe::new(base);
        probe.store_last_rx(at(base, 1));
        let closed = State::new(Phase::Closed, Why::Stopped(3), 0, WOKEN);
        probe.store_word(closed);
        let control = Arc::new(AtomicU32::new(0));
        let restarted = State::new(Phase::Connecting, Why::Asked, 0, WOKEN);
        let supervisor = {
            let (probe, control) = (probe.clone(), Arc::clone(&control));
            thread::spawn(move || {
                answer_the_wake(&probe, &control, None, None, false);
                // `Link::restart`, taken after the wake.
                probe.store_word(restarted);
            })
        };
        wake(&probe, &control);
        after_the_wake(base, probe.state(), probe.last_rx());
        supervisor.join().expect("the supervisor");
        assert_eq!(
            (probe.state(), probe.last_rx()),
            (restarted, None),
            "the wake answered while Closed"
        );
    });
    outcomes::assert_all(&[Seen::Closed, Seen::Pending, Seen::Restarted]);
}
