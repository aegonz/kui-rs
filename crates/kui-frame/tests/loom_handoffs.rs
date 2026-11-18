//! loom models of the lock-free hand-offs into a window's UI thread: the
//! wake word the thread parks on ([`WakeBits`]) and the sequence lock the
//! link tick and the fired deadline travel in ([`SeqWords`]). loom runs each
//! model under every interleaving up to the preemption bound, including
//! the older stores a load may read, and reports a thread parked forever as
//! a deadlock, so a lost wake fails the model. Two of its limits (loom's
//! README): it treats `SeqCst` accesses as `AcqRel`, which can only add
//! false alarms, and it does not explore load buffering, so a green run
//! does not rule out a bug that needs it. The hand-offs use no `SeqCst`
//! access and no fence. The wake word pairs signal and waiter through two
//! read-modify-writes of one word, and loom orders those as the memory
//! model does: each reads the last value before it in the word's
//! modification order, and one that reads a release synchronizes with it.
//!
//! The crate compiles only under `cfg(loom)`; the normal test build sees an
//! empty file. It includes `src/sync.rs` and `src/handoff.rs` by path, so in
//! this crate `cfg(all(test, loom))` holds and the shim hands the shipped
//! hand-off source loom's atomics, `OnceLock` and parker. `--cfg loom`
//! rebuilds every crate, hence the separate target directory. On the stable
//! toolchain, from the workspace root:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-frame --test loom_handoffs
//! ```
//!
//! Replay one failing model with its trace:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   LOOM_CHECKPOINT_FILE=target/loom/fail.json LOOM_CHECKPOINT_INTERVAL=1 \
//!   LOOM_LOG=trace LOOM_LOCATION=1 \
//!   cargo test --locked --release -p kui-frame --test loom_handoffs <test_name>
//! ```
//!
//! Each mutant puts one bug into `src/handoff.rs`, and the models must fail
//! on every one. Add `--cfg loom_mutant="<name>"` to `RUSTFLAGS`, quoted as
//! `RUSTFLAGS='--cfg loom --cfg loom_mutant="signal_skips_unpark"'`:
//! - `signal_skips_unpark`: a signal sets its bit and never unparks the
//!   registered waiter (the wake models deadlock).
//! - `relaxed_registration`: the waiter's first registration sets bit 31
//!   `Relaxed`, so a signal that reads the bit need not see the waiter's
//!   `Thread`, and skips the unpark (the wake models deadlock).
//! - `signal_skips_acquire`: a signal sets its bits `Release`, so reading
//!   bit 31 need not make the waiter's `Thread` visible, and it skips the
//!   unpark (the wake models deadlock).
//! - `signal_skips_release`: a signal sets its bits `Acquire`, so a waiter
//!   that reads them need not see what the signaller stored before it (the
//!   publication models read the value from before the store).
//! - `wait_checks_before_registering`: the first wait checks the word as it
//!   read it before registering, so a signal between that read and the
//!   registration finds no waiter to unpark, and the waiter parks on its
//!   stale read (the wake models deadlock). loom then aborts the process
//!   while it unwinds the model, so the other models report only when run
//!   one at a time (`-- --exact <test_name>`).
//! - `wait_skips_recheck`: `wait` returns after one park without checking
//!   the bits again, so a stale park token ends it with nothing set. At the
//!   bound above three of the four racing-bits and shutdown models fail;
//!   `wake_racing_bits_signaller_first` needs `LOOM_MAX_PREEMPTIONS=4`,
//!   because a signal before the registration does not unpark a running
//!   waiter, so a stale token there takes one more preemption.
//! - `signal_always_unparks`: a signal unparks even when its bits were all
//!   set, so unparks outnumber the bits' clear-to-set transitions (the
//!   unpark bound of the wake models fails).
//! - `take_skips_seq_recheck`: a take keeps its words without reading `seq`
//!   again, so it can return half of each of two stores.
//! - `relaxed_word_stores`: a store writes its words `Relaxed`, so a take
//!   can read a later store's word without seeing its odd `seq`.
//!
//! The presented-time ring ([`PresentedRing`], `src/presented.rs`) has its
//! own models below, and two mutants in its source:
//! - `presented_skips_seq_recheck`: a drain keeps an entry without loading
//!   the slot's sequence word again, so it can hand on the id of one push
//!   and the time of the push that lapped it.
//! - `presented_relaxed_values`: a push stores its id and time `Relaxed`,
//!   so a drain can load a later push's value without seeing its claim.

#![cfg(loom)]

// The hand-offs' own source, compiled into this crate against loom. Neither
// module is used whole here, and the library build checks their dead code.
#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code)]
#[path = "../src/handoff.rs"]
mod handoff;

#[allow(dead_code)]
#[path = "../src/presented.rs"]
mod presented;

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use handoff::{SeqWords, WakeBits};
use loom::sync::Arc;
use loom::sync::atomic::AtomicU64;
use loom::thread;
use presented::{PresentedEntry, PresentedReader, PresentedRing};

// kui's `WakeReason` bits the wake models signal, and its take policy
// (`WakeSlot::take` and `WakeSlot::take_channels` in
// `crates/kui/src/app/wake.rs`), restated over `WakeBits`.
const LINK: u32 = 1 << 0;
const PAINT: u32 = 1 << 4;
const EVENT: u32 = 1 << 9;
const DEVTOOLS: u32 = 1 << 10;
const SHUTDOWN: u32 = 1 << 11;
/// The bits `take` leaves for `take_channels`.
const CHANNEL_BITS: u32 = EVENT | DEVTOOLS | SHUTDOWN;

/// The frame bits, cleared. The channel bits and `SHUTDOWN` stay set.
fn take(wake: &WakeBits) -> u32 {
    wake.clear(!CHANNEL_BITS) & !CHANNEL_BITS
}

/// `EVENT` and `DEVTOOLS`, cleared, and `SHUTDOWN`, reported and left set.
fn take_channels(wake: &WakeBits) -> u32 {
    wake.clear(EVENT | DEVTOOLS) & CHANNEL_BITS
}

/// What one model's signals and takes did, kept in std atomics: loom does
/// not see them, so the bookkeeping adds no synchronization that could hide
/// a missing ordering.
#[derive(Default)]
struct Tally {
    /// Signals that set a clear bit, each of which unparks the waiter when
    /// one is registered: the signals that reach the unpark.
    unparks: AtomicUsize,
    /// Takes of each bit position.
    taken: [AtomicUsize; 32],
}

impl Tally {
    fn signal(&self, wake: &WakeBits, bits: u32) {
        wake.signal_with(bits, || {
            self.unparks.fetch_add(1, Ordering::SeqCst);
        });
    }

    /// Count the bits a take cleared. `SHUTDOWN` is reported, never taken.
    fn took(&self, bits: u32) {
        for (bit, taken) in self.taken.iter().enumerate() {
            if bits & !SHUTDOWN & (1 << bit) != 0 {
                taken.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    fn taken(&self, bit: u32) -> usize {
        self.taken[bit.trailing_zeros() as usize].load(Ordering::SeqCst)
    }

    fn unparks(&self) -> usize {
        self.unparks.load(Ordering::SeqCst)
    }
}

/// One wait of the UI loop: wait, take the channel bits, then the frame
/// bits, as kui's window task does. Returns everything taken or reported.
/// A wait that returned with no bit set would be an empty iteration.
fn iterate(wake: &WakeBits, tally: &Tally) -> u32 {
    wake.wait();
    let channels = take_channels(wake);
    tally.took(channels);
    let frame = take(wake);
    tally.took(frame);
    let seen = channels | frame;
    assert_ne!(seen, 0, "wait returned with no bit set");
    seen
}

/// Clear-to-set transitions of `bit` over the model: every one is taken
/// exactly once, or is still set at the end. A bit is cleared only by a take
/// that returns it.
fn transitions(tally: &Tally, wake: &WakeBits, bit: u32) -> usize {
    tally.taken(bit) + usize::from(wake.pending() & bit != 0)
}

/// Which side runs first in loom's default schedule.
///
/// loom runs the main thread until it blocks, then the spawned threads in
/// the order they were spawned, and its DPOR then backtracks threads into
/// that schedule wherever their accesses race. loom 0.7.2 keeps one last
/// access per atomic, so a race whose earlier access a later load by a
/// third party hides is not backtracked (a writer's own load of `seq` hides
/// a reader's earlier load from the writer's compare-exchange: with the
/// reader first, the sequence-lock models explored one interleaving). The
/// wake models therefore run from both ends, and the sequence-lock models
/// with the stores first, where every take races a store already made.
///
/// The UI thread is never the main thread: loom's `unpark` wakes a thread
/// out of any block, a `join` included, so a late signal would break the
/// main thread's joins. std's park token leaves a `join` alone.
#[derive(Clone, Copy, Debug)]
enum First {
    /// The main thread is a signaller (the second, in a model with two) and
    /// signals first.
    Signaller,
    /// The main thread only spawns and joins; the UI thread, spawned
    /// first, runs first and parks.
    Waiter,
}

/// One thread's part in a wake model.
type Role = fn(&WakeBits, &Tally);

/// Run the UI thread and two signallers on one wake word in the order
/// `first` names, and return the word and the tally once every thread has
/// finished.
fn run(first: First, ui: Role, [a, b]: [Role; 2]) -> (Arc<WakeBits>, Arc<Tally>) {
    let wake = Arc::new(WakeBits::new());
    let tally = Arc::new(Tally::default());
    let spawn = |role: Role| {
        let (wake, tally) = (Arc::clone(&wake), Arc::clone(&tally));
        thread::spawn(move || role(&wake, &tally))
    };
    let threads = match first {
        First::Signaller => {
            let threads = vec![spawn(ui), spawn(a)];
            b(&wake, &tally);
            threads
        }
        First::Waiter => vec![spawn(ui), spawn(a), spawn(b)],
    };
    for thread in threads {
        thread.join().expect("model thread");
    }
    (wake, tally)
}

/// The UI thread loops until it has taken a link tick and a paint request.
fn ui_until_link_and_paint(wake: &WakeBits, tally: &Tally) {
    let mut seen = 0;
    while seen & (LINK | PAINT) != LINK | PAINT {
        seen |= iterate(wake, tally);
    }
}

/// The link thread ticks twice, back to back.
fn link_ticks_twice(wake: &WakeBits, tally: &Tally) {
    tally.signal(wake, LINK);
    tally.signal(wake, LINK);
}

/// A writer requests a paint.
fn writer_requests_paint(wake: &WakeBits, tally: &Tally) {
    tally.signal(wake, PAINT);
}

/// The UI thread waits for a link tick and a paint request that race each
/// other, while the link thread ticks twice back to back. Covered: a signal
/// before the waiter registers; a signal between the waiter's empty check
/// and its park; a take against a concurrent `fetch_or`; two distinct bits
/// racing; two signals of one bit coalescing.
///
/// No wake is lost (loom reports a deadlock otherwise), no wait returns
/// empty, each clear-to-set transition of a bit is taken exactly once
/// (never lost, never twice), and a signal unparks only when it set a
/// clear bit, so unparks never outnumber the transitions.
///
/// The unpark bound counts transitions per bit, because `WakeBits` unparks
/// per bit (its doc says why): when LINK and PAINT race onto an empty word,
/// both signals unpark, for one empty-to-set transition of the word. The
/// `signal_always_unparks` mutant fails the bound when the two LINK signals
/// coalesce.
fn racing_bits(first: First) {
    loom::model(move || {
        let (wake, tally) = run(
            first,
            ui_until_link_and_paint,
            [link_ticks_twice, writer_requests_paint],
        );
        let link_transitions = transitions(&tally, &wake, LINK);
        assert!(
            (1..=2).contains(&link_transitions),
            "two LINK signals made {link_transitions} transitions (taken {}, pending {})",
            tally.taken(LINK),
            wake.pending() & LINK != 0,
        );
        let paint_transitions = transitions(&tally, &wake, PAINT);
        assert_eq!(
            paint_transitions, 1,
            "one PAINT signal is taken exactly once"
        );
        assert_eq!(
            wake.pending() & !(LINK | PAINT),
            0,
            "no bit appears that nobody signalled"
        );
        let all_transitions = link_transitions + paint_transitions;
        assert!(
            tally.unparks() <= all_transitions,
            "{} unparks for {all_transitions} clear-to-set transitions",
            tally.unparks(),
        );
    });
}

#[test]
fn wake_racing_bits_signaller_first() {
    racing_bits(First::Signaller);
}

#[test]
fn wake_racing_bits_waiter_first() {
    racing_bits(First::Waiter);
}

/// The UI thread loops until an iteration reports `SHUTDOWN`, then checks
/// that it stays: still pending after a frame take, reported by the next
/// channel take, and a wait after it returns at once (a park there would
/// deadlock the model).
fn ui_until_shutdown(wake: &WakeBits, tally: &Tally) {
    while iterate(wake, tally) & SHUTDOWN == 0 {}
    tally.took(take(wake));
    assert_ne!(wake.pending() & SHUTDOWN, 0, "SHUTDOWN survives a take");
    let channels = take_channels(wake);
    tally.took(channels);
    assert_ne!(channels & SHUTDOWN, 0, "every channel take reports it");
    wake.wait();
}

/// The link thread ticks once.
fn link_ticks_once(wake: &WakeBits, tally: &Tally) {
    tally.signal(wake, LINK);
}

/// The host closes the window: a last event arrives and the event channel's
/// last sender drops (`EVENT` twice, back to back), then the host asks the
/// loop to end (`SHUTDOWN`).
fn host_closes(wake: &WakeBits, tally: &Tally) {
    tally.signal(wake, EVENT);
    tally.signal(wake, EVENT);
    tally.signal(wake, SHUTDOWN);
}

/// The host asks the loop to end while the link thread ticks. The loop ends
/// at the first iteration that reports `SHUTDOWN`, which survives every
/// take, a racing `fetch_or` included. Every clear-to-set transition of the
/// other bits is still taken exactly once or left pending, and unparks never
/// outnumber the transitions: where the two `EVENT` signals coalesce, the
/// `signal_always_unparks` mutant fails that bound.
fn shutdown(first: First) {
    loom::model(move || {
        let (wake, tally) = run(first, ui_until_shutdown, [link_ticks_once, host_closes]);
        let link_transitions = transitions(&tally, &wake, LINK);
        assert_eq!(link_transitions, 1, "LINK delivered once");
        let event_transitions = transitions(&tally, &wake, EVENT);
        assert!(
            (1..=2).contains(&event_transitions),
            "two EVENT signals made {event_transitions} transitions"
        );
        assert_ne!(wake.pending() & SHUTDOWN, 0, "SHUTDOWN stays set");
        // `SHUTDOWN` is signalled once and never cleared: one transition.
        let all_transitions = link_transitions + event_transitions + 1;
        assert!(
            tally.unparks() <= all_transitions,
            "{} unparks for {all_transitions} clear-to-set transitions",
            tally.unparks()
        );
    });
}

#[test]
fn wake_shutdown_survives_take_signaller_first() {
    shutdown(First::Signaller);
}

#[test]
fn wake_shutdown_survives_take_waiter_first() {
    shutdown(First::Waiter);
}

/// A publication model: a signaller stores a value, then signals `PAINT`,
/// and the UI thread, once its take returns the bit, must read that value.
/// The value is a loom atomic, stored and loaded `Relaxed`, so only the
/// wake word orders it: the release half of the signal's `fetch_or`, read
/// by the waiter's acquiring reads of the word.
///
/// loom joins the unparker's history into the unparked thread at every
/// unpark, so a signal that unparks the waiter also publishes through the
/// unpark. The case this model rests on is a signal before the
/// registration, which unparks nobody: the waiter reads the bit in its
/// first read of the word or in its registration, and never parks. There
/// the `signal_skips_release` mutant lets the load read the value from
/// before the store.
///
/// The word and the value are shared through std's `Arc`, which loom does
/// not see. Once loom reports a deadlock it has no active thread, and a
/// loom `Arc` dropped while a model thread unwinds calls into it and aborts
/// the process, so the other models would not report. In this model the
/// thread that blocks last in a deadlock still holds the shared state, so
/// with loom's `Arc` every mutant that deadlocks it would abort the run.
/// loom tracks no synchronization through std's `Arc`, so it hides no
/// missing ordering.
fn publishes(first: First) {
    loom::model(move || {
        let wake = std::sync::Arc::new(WakeBits::new());
        let stored = std::sync::Arc::new(AtomicU64::new(0));
        let ui = {
            let (wake, stored) = (std::sync::Arc::clone(&wake), std::sync::Arc::clone(&stored));
            thread::spawn(move || {
                wake.wait();
                assert_eq!(take(&wake), PAINT, "the one signal's bit");
                assert_eq!(
                    stored.load(Ordering::Relaxed),
                    1,
                    "the waiter that took the bit sees what the signaller stored before it"
                );
            })
        };
        let signaller = move || {
            stored.store(1, Ordering::Relaxed);
            wake.signal(PAINT);
        };
        match first {
            First::Signaller => {
                signaller();
                ui.join().expect("ui thread");
            }
            First::Waiter => {
                let signaller = thread::spawn(signaller);
                ui.join().expect("ui thread");
                signaller.join().expect("signaller");
            }
        }
    });
}

#[test]
fn wake_publishes_stores_signaller_first() {
    publishes(First::Signaller);
}

#[test]
fn wake_publishes_stores_waiter_first() {
    publishes(First::Waiter);
}

/// Store `k` of a sequence-lock model: every word derived from `k`, so a
/// tuple made of two stores' words is caught. For the link tick the words
/// stand for V(k), V(k+1), the period and a flag word.
fn tuple<const N: usize>(k: u64) -> [u64; N] {
    std::array::from_fn(|word| (word as u64 + 1) * 100 + k)
}

/// Which store `words` is, failing on a torn tuple.
fn whole<const N: usize>(words: [u64; N]) -> u64 {
    let k = words[0] - 100;
    assert_eq!(words, tuple(k), "a take returned words of two stores");
    k
}

/// Check one take of a single-writer cell against `last`, the store taken
/// last: whole, and newer than `last`.
fn check_take<const N: usize>(last: &mut u64, taken: Option<[u64; N]>) {
    if let Some(words) = taken {
        let k = whole(words);
        assert!(k > *last, "store {k} taken after store {last}");
        *last = k;
    }
}

/// The link thread stores `STORES` back to back while the UI thread takes
/// `TAKES` times, then once more after the link thread is quiet. Covered:
/// a take between any two of the stores' atomic steps; a store between a
/// take's first `seq`, its words and its second `seq`; back-to-back stores.
///
/// A take returns nothing or one whole stored tuple, never two halves;
/// never the same store twice; takes are monotone; and once the writer is
/// quiet the next take returns the last store unless it was taken already.
fn seq_words_model<const N: usize, const STORES: u64, const TAKES: usize>() {
    loom::model(|| {
        let cell = Arc::new(SeqWords::<N>::new());
        let ui = {
            let cell = Arc::clone(&cell);
            thread::spawn(move || {
                let mut last = 0;
                for _ in 0..TAKES {
                    check_take(&mut last, cell.take());
                }
                last
            })
        };
        // This thread is the link thread, and stores first (see `First`).
        for k in 1..=STORES {
            cell.store(tuple(k));
        }
        let mut last = ui.join().expect("ui thread");
        // The UI thread's next take, with the link thread quiet. The join
        // orders the UI thread's takes before it, so one thread still takes
        // at a time.
        let quiet = cell.take();
        if last < STORES {
            assert_eq!(
                quiet,
                Some(tuple(STORES)),
                "the last store, once the writer is quiet"
            );
        } else {
            assert_eq!(quiet, None, "store {STORES} was taken already");
        }
        check_take(&mut last, quiet);
        assert_eq!(cell.take(), None, "a quiet cell is taken once");
    });
}

/// The link tick: V(k), V(k+1), the period and a flag word.
#[test]
fn seq_words_four_words_never_tear() {
    seq_words_model::<4, 2, 2>();
}

/// The fired deadline: one word.
#[test]
fn seq_words_one_word_never_tears() {
    seq_words_model::<1, 3, 2>();
}

/// Two link sources store into one window around a source switch while the
/// UI thread takes. The claim keeps their words apart, and once both are
/// quiet the next take returns the store that claimed last, unless the
/// racing take already returned it.
#[test]
fn seq_words_two_writers_never_interleave() {
    loom::model(|| {
        let cell = Arc::new(SeqWords::<4>::new());
        // The order the stores claimed `seq`, recorded while each holds the
        // claim. A std mutex: loom does not see it, and the claim already
        // keeps the two pushes apart.
        let claims = Arc::new(Mutex::new(Vec::new()));
        // The stores are spawned first, so they run first (see `First`).
        let writers = [1, 2].map(|k| {
            let (cell, claims) = (Arc::clone(&cell), Arc::clone(&claims));
            thread::spawn(move || {
                cell.store_with(tuple(k), || claims.lock().expect("claims").push(k));
            })
        });
        let ui = {
            let cell = Arc::clone(&cell);
            thread::spawn(move || cell.take().map(whole))
        };
        for writer in writers {
            writer.join().expect("link source");
        }
        let raced = ui.join().expect("ui thread");
        let last = *claims.lock().expect("claims").last().expect("two claims");
        let quiet = cell.take().map(whole);
        if raced == Some(last) {
            assert_eq!(quiet, None, "store {last} was taken already");
        } else {
            assert_eq!(quiet, Some(last), "the store that claimed last");
        }
    });
}

/// Push `k` of a presented-ring model: its time is derived from its id, so
/// an entry made of two pushes' words is caught.
fn reading(k: u64) -> PresentedEntry {
    PresentedEntry {
        drawable_id: k,
        presented_host_s: k as f64 + 0.5,
    }
}

/// Drain `ring` once, checking every entry is whole, and return the ids.
fn drain_whole(ring: &PresentedRing, reader: &mut PresentedReader) -> Vec<u64> {
    let mut ids = Vec::new();
    ring.drain(reader, |entry| {
        assert_eq!(
            entry.presented_host_s,
            entry.drawable_id as f64 + 0.5,
            "a drain returned the id of one push and the time of another"
        );
        ids.push(entry.drawable_id);
    });
    ids
}

/// The presented handler pushes twice into a one-entry ring while the
/// render thread drains, then the render thread drains once more with the
/// handler quiet. Covered: a drain between any two of a push's atomic
/// steps, and a push that laps the entry a drain is reading.
///
/// No entry is torn, entries come out in push order, and once the handler
/// is quiet every push was read or counted as dropped.
#[test]
fn presented_ring_never_tears_while_draining() {
    loom::model(|| {
        let ring = Arc::new(PresentedRing::new(1));
        let render = {
            let ring = Arc::clone(&ring);
            thread::spawn(move || {
                let mut reader = PresentedReader::new();
                let ids = drain_whole(&ring, &mut reader);
                (reader, ids)
            })
        };
        // This thread is the handler, and pushes first (see `First`).
        ring.push(reading(1));
        ring.push(reading(2));
        let (mut reader, mut ids) = render.join().expect("render thread");
        ids.extend(drain_whole(&ring, &mut reader));
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
        assert_eq!(ids.len() as u64 + reader.dropped(), 2, "{ids:?}");
        assert_eq!(ids.last(), Some(&2), "the newest push survives the lap");
    });
}

/// Two handlers push into the same slot of a one-entry ring at once while
/// the render thread drains. The claim keeps their words apart, the
/// earlier ticket gives its entry up when the later one claimed first, and
/// once both are quiet every push was read or counted as dropped.
#[test]
fn presented_ring_two_handlers_never_interleave() {
    loom::model(|| {
        let ring = Arc::new(PresentedRing::new(1));
        let second = {
            let ring = Arc::clone(&ring);
            thread::spawn(move || ring.push(reading(2)))
        };
        let render = {
            let ring = Arc::clone(&ring);
            thread::spawn(move || {
                let mut reader = PresentedReader::new();
                let ids = drain_whole(&ring, &mut reader);
                (reader, ids)
            })
        };
        ring.push(reading(1));
        second.join().expect("second handler");
        let (mut reader, mut ids) = render.join().expect("render thread");
        ids.extend(drain_whole(&ring, &mut reader));
        assert_eq!(ids.len() as u64 + reader.dropped(), 2, "{ids:?}");
        assert!(drain_whole(&ring, &mut reader).is_empty(), "read once");
    });
}

/// The handler pushes three times into a two-entry ring while the render
/// thread drains, then the render thread drains once more with the handler
/// quiet. The third push laps the first, so a drain can meet a lapped slot
/// with a capacity above one: the lap skip `(seq - 1) / 2 + 1 - capacity`
/// is modelled with `capacity` 2.
///
/// No entry is torn, entries come out in push order, the newest survives,
/// and every push was read or counted as dropped.
#[test]
fn presented_ring_laps_a_two_entry_ring() {
    loom::model(|| {
        let ring = Arc::new(PresentedRing::new(2));
        let render = {
            let ring = Arc::clone(&ring);
            thread::spawn(move || {
                let mut reader = PresentedReader::new();
                let ids = drain_whole(&ring, &mut reader);
                (reader, ids)
            })
        };
        ring.push(reading(1));
        ring.push(reading(2));
        ring.push(reading(3));
        let (mut reader, mut ids) = render.join().expect("render thread");
        ids.extend(drain_whole(&ring, &mut reader));
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
        assert_eq!(ids.len() as u64 + reader.dropped(), 3, "{ids:?}");
        assert_eq!(ids.last(), Some(&3), "the newest push survives the lap");
        assert!(ids.contains(&2), "the push the lap left in place is read");
    });
}

/// Two handlers push into a ring with room for both while the render
/// thread drains: nothing is dropped, and each entry is read exactly once.
#[test]
fn presented_ring_with_room_keeps_every_entry() {
    loom::model(|| {
        let ring = Arc::new(PresentedRing::new(2));
        let second = {
            let ring = Arc::clone(&ring);
            thread::spawn(move || ring.push(reading(2)))
        };
        let render = {
            let ring = Arc::clone(&ring);
            thread::spawn(move || {
                let mut reader = PresentedReader::new();
                let ids = drain_whole(&ring, &mut reader);
                (reader, ids)
            })
        };
        ring.push(reading(1));
        second.join().expect("second handler");
        let (mut reader, mut ids) = render.join().expect("render thread");
        ids.extend(drain_whole(&ring, &mut reader));
        ids.sort_unstable();
        assert_eq!(ids, [1, 2]);
        assert_eq!(reader.dropped(), 0);
    });
}
