//! loom models of the hand-offs between a writer thread and the UI thread:
//! the sequence lock of [`Latest`], the claims and recycled slots of
//! [`Shared`], the window's changed bits ([`Changes`]) and the inbox. loom
//! runs each model under every interleaving up to the preemption bound,
//! including the older stores a load may read, and reports a write to a
//! `loom::cell::UnsafeCell` that overlaps a live read with no
//! happens-before edge, so a slot recycled while it is still read fails a
//! model. Its limits (loom's README): `SeqCst` is treated as `AcqRel`, and
//! load buffering is not explored. These sources use no `SeqCst` and no
//! fence.
//!
//! The crate compiles only under `cfg(loom)`. It includes the shipped
//! sources by path, in the library's module layout, so `cfg(all(test,
//! loom))` holds in them and `src/cells/sync.rs` hands them loom's atomics,
//! locks, `Arc` and `UnsafeCell`. `--cfg loom` rebuilds every crate, hence
//! the separate target directory. From the workspace root, at the gate's
//! bound:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-core --test loom_cells
//! ```

#![cfg(loom)]

// The cells' and the inbox's own source, compiled into this crate against
// loom. Not every item is used here; the library build checks dead code.
#[allow(dead_code)]
#[path = "../src/cells"]
mod cells {
    pub(crate) mod changed;
    pub(crate) mod latest;
    pub(crate) mod shared;
    pub(crate) mod sync;

    pub(crate) use changed::{CellId, Changes, Mark};
}

#[allow(dead_code)]
#[path = "../src/inbox.rs"]
mod inbox;

use std::sync::atomic::{AtomicUsize, Ordering};

use cells::Changes;
use cells::latest::Latest;
use cells::shared::Shared;
use inbox::{Budget, Inbox, Overflow};
use loom::sync::atomic::AtomicBool;
use loom::thread;

/// A change set whose wakes are counted in a std atomic, which loom does
/// not see, so counting adds no synchronization that could hide a missing
/// ordering (loom runs one thread at a time).
fn counted_changes() -> (Changes, std::sync::Arc<AtomicUsize>) {
    let wakes = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&wakes);
    let changes = Changes::new(64, move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    (changes, wakes)
}

/// The writer stores `[k; 3]` for k = 1, 2 while the UI thread takes the
/// changed bits and reads, twice. A read is one whole store, never older
/// than the last read; a taken bit brings at least the store before it;
/// once the writer is quiet the cell holds the last store, and a bit still
/// set has its summary set, so the window was woken.
#[test]
fn latest_reads_are_whole_and_the_bit_brings_the_value() {
    loom::model(|| {
        let (changes, wakes) = counted_changes();
        let (cell, mut tx) = Latest::new(&changes, [0_u64; 3]);
        let ui = {
            let (cell, changes) = (cell.clone(), changes.clone());
            thread::spawn(move || {
                let mut last = 0;
                for _ in 0..2 {
                    let marked = changes.take(|_| {});
                    let words = cell.get();
                    assert!(words.iter().all(|w| *w == words[0]), "torn: {words:?}");
                    assert!(words[0] >= last, "read {} after {last}", words[0]);
                    assert!(!marked || words[0] >= 1, "the bit came without its store");
                    last = words[0];
                }
            })
        };
        // The writer stores first (kui-frame's `First`: every read then
        // races a store already made).
        for k in 1..=2 {
            tx.store([k; 3]);
        }
        ui.join().expect("ui thread");
        assert_eq!(
            cell.get(),
            [2; 3],
            "the last store, once the writer is quiet"
        );
        let summary = changes.is_changed();
        if changes.take(|_| {}) {
            assert!(summary && wakes.load(Ordering::SeqCst) >= 1);
        }
    });
}

/// The writer publishes three times, so it recycles a slot, while a reader
/// claims twice. A claimed publication is whole and never older than the
/// last; loom fails the model if a store writes a slot while a claim on it
/// is live. Once quiet, the cell holds the last store. Run from both ends,
/// as the changed-bits models are.
fn shared_model(writer_first: bool) {
    loom::model(move || {
        let (changes, _) = counted_changes();
        let (shared, mut tx) = Shared::new(&changes, [0_u64; 2]);
        let read = {
            let shared = shared.clone();
            move || {
                let mut last = 0;
                for _ in 0..2 {
                    let read = shared.get();
                    assert_eq!(read[0], read[1], "torn publication");
                    assert!(read[0] >= last, "read {} after {last}", read[0]);
                    last = read[0];
                }
            }
        };
        let mut write = move || {
            for k in 1..=3 {
                tx.store_with(|_| [k; 2]);
            }
        };
        if writer_first {
            let reader = thread::spawn(read);
            write();
            reader.join().expect("reader");
        } else {
            let writer = thread::spawn(write);
            read();
            writer.join().expect("writer");
        }
        assert_eq!(*shared.get(), [3; 2]);
    });
}

#[test]
fn shared_claims_keep_their_slot_from_the_writer_writer_first() {
    shared_model(true);
}

#[test]
fn shared_claims_keep_their_slot_from_the_writer_reader_first() {
    shared_model(false);
}

/// Two cells marked on a writer thread while the UI thread takes once:
/// every mark is taken by that take or is still pending, and a pending
/// mark has its summary set (the waker ran after the UI cleared it). Run
/// from both ends (kui-frame's `First`): loom 0.7.2 keeps one last access
/// per atomic, so one schedule alone can hide a race from its backtracking.
fn changes_model(writer_first: bool) {
    loom::model(move || {
        let (changes, wakes) = counted_changes();
        let (a, b) = (changes.register(), changes.register());
        let mark = move || {
            a.set();
            b.set();
            (a, b)
        };
        let ui = {
            let changes = changes.clone();
            move || {
                let mut seen = 0_u64;
                changes.take(|id| seen |= 1 << id.index());
                seen
            }
        };
        let (seen, marks) = if writer_first {
            let ui = thread::spawn(ui);
            let marks = mark();
            (ui.join().expect("ui thread"), marks)
        } else {
            let writer = thread::spawn(mark);
            let seen = ui();
            (seen, writer.join().expect("writer"))
        };
        let summary = changes.is_changed();
        let mut pending = 0_u64;
        changes.take(|id| pending |= 1 << id.index());
        assert_eq!(seen | pending, 0b11, "a mark was lost");
        assert!(pending == 0 || summary, "a pending mark with no wake");
        assert!(wakes.load(Ordering::SeqCst) >= 1);
        drop(marks);
    });
}

#[test]
fn changes_never_lose_a_mark_or_its_wake_writer_first() {
    changes_model(true);
}

#[test]
fn changes_never_lose_a_mark_or_its_wake_ui_first() {
    changes_model(false);
}

/// A producer pushes three events into an inbox of one; the UI thread
/// drains until it has all three or the producer is done and a drain finds
/// nothing. All three arrive, in order: the full inbox makes the producer
/// wait, and the drain wakes it.
#[test]
fn a_full_inbox_waits_and_loses_nothing() {
    loom::model(|| {
        let (changes, _) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 1, Overflow::Block);
        let done = loom::sync::Arc::new(AtomicBool::new(false));
        let producer = {
            let done = loom::sync::Arc::clone(&done);
            thread::spawn(move || {
                for k in 1..=3 {
                    tx.push(k).expect("open");
                }
                done.store(true, loom::sync::atomic::Ordering::Release);
            })
        };
        let mut seen = Vec::new();
        loop {
            let finished = done.load(loom::sync::atomic::Ordering::Acquire);
            let drained = inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
            if seen.len() == 3 || (finished && drained.applied == 0) {
                break;
            }
            thread::yield_now();
        }
        producer.join().expect("producer");
        assert_eq!(seen, [1, 2, 3]);
    });
}

/// The inbox's bit across threads. Two events are pushed into an inbox of
/// four (by one producer, or by two cloned producers, one each) while the
/// UI thread takes the changed bits twice and drains one event each time
/// the inbox is reported, so a leftover re-marks it. Once the producers
/// are done, an event not yet applied has the inbox's bit and the summary
/// set (the window was woken for it), and a last drain yields it.
fn inbox_mark_model(producers: usize) {
    loom::model(move || {
        let (changes, wakes) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 4, Overflow::Block);
        let id = inbox.id();
        let handles = if producers == 1 {
            vec![thread::spawn(move || {
                tx.push(1).expect("open");
                tx.push(2).expect("open");
            })]
        } else {
            let second = tx.clone();
            vec![
                thread::spawn(move || tx.push(1).expect("open")),
                thread::spawn(move || second.push(2).expect("open")),
            ]
        };
        let mut seen = Vec::new();
        for _ in 0..2 {
            let mut reported = false;
            changes.take(|cell| reported |= cell == id);
            if reported {
                inbox.drain(Budget::events(1), |event| seen.push(*event));
            }
        }
        for handle in handles {
            handle.join().expect("producer");
        }
        if seen.len() < 2 {
            assert!(changes.is_changed(), "an event waits with no wake");
            let mut reported = false;
            changes.take(|cell| reported |= cell == id);
            assert!(reported, "an event waits with no bit");
        }
        inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
        if producers > 1 {
            // Two producers' events may interleave either way.
            seen.sort_unstable();
        }
        assert_eq!(seen, [1, 2]);
        assert!(wakes.load(Ordering::SeqCst) >= 1);
    });
}

#[test]
fn an_inbox_is_marked_until_its_events_are_drained_one_producer() {
    inbox_mark_model(1);
}

#[test]
fn an_inbox_is_marked_until_its_events_are_drained_two_producers() {
    inbox_mark_model(2);
}
