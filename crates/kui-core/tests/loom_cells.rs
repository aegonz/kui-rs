//! loom models of the hand-offs between a writer thread and the UI thread:
//! the sequence lock of [`Latest`] (two stores inside one read, and a
//! drain's capped capture), the claims and recycled slots of
//! [`Shared`] and its store's compare, the drain's capture into a window's
//! cell rows, the window's changed bits ([`Changes`]) and the exposure
//! that clears a waker's cover flag (`Changes::uncover`), the inbox (its
//! merge at every push, the waker a full non-blocking push leaves, and the
//! producers a full blocking push parks), the latest map (and its paged
//! `set_all`), the row table (a slot assigned while its row is
//! written, two writers beside the UI thread and the worker, the worker's
//! wait and a write waking it, a removal racing the worker's take, a reuse
//! racing it, a worker's free racing the slot's move, the drain's carry
//! racing a writer, a drain beside a writer with no lock and beside
//! writes to two slots, the shown cells'
//! hand-off alone, a move beside writes to both keys, a spent drain
//! between writes, an insert between two pages of an extend, an extend
//! the close meets, two extends at once, an extend whose chunks another
//! extend's growth used, the close meeting its top-up, an assign beside a
//! paging writer, single-row writes beside a bulk writer, a single-row
//! write beside a UI end, all three at once, and a bulk writer's aside
//! for a single-row count that stays up), a later window's subscription
//! to a cell made for several (the pairing per cell shape, and the slots'
//! reuse across a writer, a last drop and a drain), and a window's host
//! outbox (`src/host/outbox.rs`) as the producer of the hand-off's take: a
//! cancel removes its request still queued or follows it, and a close
//! racing a push answers every job once. loom runs each model under every
//! interleaving up to the preemption bound, including the older stores a
//! load may read, and reports a write to a `loom::cell::UnsafeCell` that
//! overlaps a live read with no happens-before edge, so a slot recycled
//! while it is still read fails a model. Its limits (loom's README):
//! `SeqCst` is treated as `AcqRel`, and load buffering is not explored.
//! These sources use no `SeqCst` and no fence.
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
    pub(crate) mod marks;
    pub(crate) mod row_table;
    pub(crate) mod seqlock;
    pub(crate) mod shared;
    pub(crate) mod sync;

    pub(crate) use changed::{CellId, Changes, Feed, Mark};
}

#[allow(dead_code)]
#[path = "../src/inbox.rs"]
mod inbox;

#[allow(dead_code)]
#[path = "../src/latest_map.rs"]
mod latest_map;

#[allow(dead_code)]
#[path = "../src/host/outbox.rs"]
mod outbox;

use std::sync::atomic::{AtomicUsize, Ordering};

use cells::Changes;
use cells::latest::Latest;
use cells::row_table::{AsideCounts, CHUNK, Capacity, LOOK, NO_ROW, PAGE, RowError, RowTable};
use cells::seqlock::WordGroup;
use cells::shared::Shared;
use inbox::{Budget, Closed, Inbox, Never, Tail, TryPushError};
use kui_types::host::{
    Activate, Executor, HostError, HostJob, HostReply, HostRequest, ReplySink, Ticket,
};
use latest_map::LatestMap;
use loom::sync::atomic::AtomicBool;
use loom::thread;
use outbox::HostOutbox;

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
                    let words = cell.read_now();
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
            cell.read_now(),
            [2; 3],
            "the last store, once the writer is quiet"
        );
        let summary = changes.is_changed();
        if changes.take(|_| {}) {
            assert!(summary && wakes.load(Ordering::SeqCst) >= 1);
        }
    });
}

/// Whether a three-word read is one store's words: `[k, k, k, 0]`.
fn whole(words: [u64; 4]) -> bool {
    words[..3].iter().all(|word| *word == words[0]) && words[3] == 0
}

/// The writer stores `[k; 3]` for k = 1, 2 into a three-word group while a
/// reader reads it in tries of one, counting them, then with `read` and
/// `try_read` (F-798e's double buffer). Each read is one store's words and
/// never older than the read before; once the writer is quiet, the group
/// holds the last store. In some interleaving both stores finish inside
/// one try, the second writing the copy that try read (its words may mix
/// two stores until the try re-checks `seq`), so the read retries. The
/// witness below shows only that some read retried; that the two-store
/// interleaving is explored is shown by the broken copies that must fail
/// this model (word loads, word stores, the publish or the first `seq`
/// load made `Relaxed`).
#[test]
fn a_read_two_stores_finish_inside_retries_and_is_whole() {
    let most = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = std::sync::Arc::clone(&most);
    model_counted("two stores inside a read", move || {
        let group = loom::sync::Arc::new(WordGroup::new(3, [0; 4]));
        let reader = {
            let (group, seen) = (loom::sync::Arc::clone(&group), std::sync::Arc::clone(&seen));
            thread::spawn(move || {
                let mut tries = 1;
                let first = loop {
                    if let Some(words) = group.read_within(1) {
                        break words;
                    }
                    tries += 1;
                };
                seen.fetch_max(tries, Ordering::SeqCst);
                let second = group.read();
                let third = group.try_read().expect("a group made present stays so");
                for words in [first, second, third] {
                    assert!(whole(words), "torn: {words:?}");
                }
                assert!(
                    first[0] <= second[0] && second[0] <= third[0],
                    "a read went back"
                );
            })
        };
        group.write([1; 4]);
        group.write([2; 4]);
        reader.join().expect("reader");
        assert_eq!(
            group.read(),
            [2, 2, 2, 0],
            "the last store, once the writer is quiet"
        );
    });
    assert!(
        most.load(Ordering::SeqCst) >= 2,
        "no read retried in any interleaving"
    );
}

/// One drain of [`a_capped_capture_keeps_its_row_and_loses_no_store`]'s
/// window: take the bits, then capture the cell if its bit was taken, as
/// `Rows::take` does. `true` when the capture capped, leaving `row`.
fn drain_capped(cell: &Latest<[u64; 3]>, row: &mut [u64; 4], changes: &Changes) -> bool {
    let id = cell.id();
    let mut taken = false;
    changes.take(|bit| taken |= bit == id);
    if !taken {
        return false;
    }
    let mut words = *row;
    if !cell.inner.read_bounded_into(&mut words) {
        assert_eq!(words, *row, "a capped capture wrote the row");
        return true;
    }
    assert!(whole(words), "torn: {words:?}");
    assert!(words[0] >= row[0], "the capture went back");
    *row = words;
    false
}

/// A drain's capture with its tries capped (one try under the models)
/// against a writer storing a three-word `Latest` twice (F-798e): a store
/// that finishes inside the try caps the capture, and the row keeps its
/// value. Every captured value is whole and never older, and once the
/// writer is quiet one more drain leaves the row on the last store: the
/// store that capped a capture marked the cell after it, so no store is
/// lost. Across the interleavings some capture capped. The drain is a copy
/// of `Rows::take`'s, since `rows.rs` is not compiled into these models
/// (its early return, which skips the capped cell's readers, is the unit
/// test `a_capture_raced_in_every_try_keeps_its_row_until_the_next_drain`),
/// and the cell is made for one window.
#[test]
fn a_capped_capture_keeps_its_row_and_loses_no_store() {
    let capped = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&capped);
    model_counted("a capped capture", move || {
        let (changes, _) = counted_changes();
        let (cell, mut tx) = Latest::new(&changes, [0_u64; 3]);
        let ui = {
            let counter = std::sync::Arc::clone(&counter);
            thread::spawn(move || {
                let mut row = cell.inner.read();
                assert!(whole(row), "torn: {row:?}");
                for _ in 0..2 {
                    if drain_capped(&cell, &mut row, &changes) {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                }
                (cell, changes, row)
            })
        };
        for k in 1..=2 {
            tx.store([k; 3]);
        }
        let (cell, changes, mut row) = ui.join().expect("ui thread");
        assert!(
            !drain_capped(&cell, &mut row, &changes),
            "a quiet writer races no try"
        );
        assert_eq!(row, [2, 2, 2, 0], "a capped capture lost a store");
    });
    assert!(
        capped.load(Ordering::SeqCst) > 0,
        "no interleaving capped a capture"
    );
}

/// The writer publishes three times, so it recycles a slot, while a reader
/// claims twice. A claimed publication is whole and never older than the
/// last; loom fails the model if a store writes a slot while a claim on it
/// is live. Once quiet, the cell holds the last store. Run from both ends,
/// as the changed-bits models are.
fn shared_model(writer_first: bool) {
    loom::model(move || {
        let (changes, _) = counted_changes();
        // One window's slots: three, so the writer recycles each slot and
        // every store finds a free one only if it sees the reader's release
        // before its last claim.
        let (shared, mut tx) = Shared::new(&changes, [0_u64; 2]);
        let read = {
            let shared = shared.clone();
            move || {
                let mut last = 0;
                for _ in 0..2 {
                    let read = shared.claim_now();
                    assert_eq!(read[0], read[1], "torn publication");
                    assert!(read[0] >= last, "read {} after {last}", read[0]);
                    last = read[0];
                }
            }
        };
        let mut write = move || {
            for k in 1..=3 {
                assert!(tx.free().is_some(), "store {k} would wait");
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
        assert_eq!(*shared.claim_now(), [3; 2]);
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

/// The store's compare against a reader (one window: three slots). The
/// writer stores 1, then 1 again (equal: compared before any slot is
/// looked for), then makes 1 in a free slot with `store_with` (equal: left
/// there, unpublished), then stores 2, which may recycle that slot, while
/// a reader claims twice. The compare reads the current slot beside the
/// reader's read, and the equal `store_with` writes a slot it never
/// publishes; loom fails the model if either write overlaps a live read. A
/// claimed publication is whole and never older than the last, the equal
/// stores report so, and once quiet the cell holds 2.
fn equal_store_model(writer_first: bool) {
    loom::model(move || {
        let (changes, _) = counted_changes();
        let (shared, mut tx) = Shared::new(&changes, [0_u64; 2]);
        let read = {
            let shared = shared.clone();
            move || {
                let mut last = 0;
                for _ in 0..2 {
                    let read = shared.claim_now();
                    assert_eq!(read[0], read[1], "torn publication");
                    assert!(read[0] >= last, "read {} after {last}", read[0]);
                    last = read[0];
                }
            }
        };
        let mut write = move || {
            assert!(tx.store([1; 2]));
            assert!(!tx.store([1; 2]), "an equal store published");
            assert!(!tx.store_with(|_| [1; 2]), "an equal store_with published");
            assert!(tx.store([2; 2]));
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
        assert_eq!(*shared.claim_now(), [2; 2]);
    });
}

#[test]
fn an_equal_store_compares_beside_readers_writer_first() {
    equal_store_model(true);
}

#[test]
fn an_equal_store_compares_beside_readers_reader_first() {
    equal_store_model(false);
}

/// A window's rows for the capture model's two cells, kept as `Rows`
/// keeps them: the `Latest`'s word, and a claim on the `Shared`'s slot.
struct Window {
    changes: Changes,
    price: Latest<u64>,
    replay: Shared<u64>,
    row_price: u64,
    held: usize,
    row_replay: u64,
}

impl Window {
    /// The first reads: each cell gets its row.
    fn new(changes: Changes, price: Latest<u64>, replay: Shared<u64>) -> Self {
        let row_price = price.inner.read()[0];
        let held = replay.inner.claim();
        let mut window = Self {
            changes,
            price,
            replay,
            row_price,
            held,
            row_replay: 0,
        };
        window.row_replay = window.look();
        window
    }

    /// A phase's read of the held publication.
    fn look(&self) -> u64 {
        let view = self.replay.inner.read(self.held);
        // SAFETY: the window holds a claim on `held`.
        unsafe { view.deref() }.expect("published")
    }

    /// The drain: take the bits, then capture each reported cell, the
    /// `Shared` by releasing the old publication and then claiming the new.
    fn drain(&mut self) {
        let (mut price_bit, mut replay_bit) = (false, false);
        let (price, replay) = (self.price.id(), self.replay.id());
        self.changes.take(|id| {
            price_bit |= id == price;
            replay_bit |= id == replay;
        });
        if price_bit {
            let word = self.price.inner.read()[0];
            assert!(word >= self.row_price, "the price went back");
            self.row_price = word;
        }
        if replay_bit {
            self.replay.inner.capture(&mut self.held);
            let value = self.look();
            assert!(value >= self.row_replay, "the publication went back");
            self.row_replay = value;
        }
    }

    /// Two frames: a phase read, then the next drain, twice.
    fn frames(&mut self) {
        for _ in 0..2 {
            assert_eq!(self.look(), self.row_replay);
            self.drain();
        }
    }
}

/// The drain's capture into a window's cell rows, against a writer. The
/// writer stores a one-word `Latest` and publishes a `Shared` (one window:
/// three slots), three times each, so it can retire and then rewrite any
/// slot, while the UI thread runs two frames of [`Window`]: it keeps
/// reading the publication its row holds, and its drains capture each
/// reported cell. Release-old-then-claim-new never lets a writer recycle a
/// slot a reader holds: loom fails the model if the writer writes the slot
/// the row holds while it is read. A capture never goes back, and once the
/// writer is done, one more drain leaves the rows on the last stores: a bit
/// the UI took always brought its store with it. Every store finds a free
/// slot: a claim and a swap are `AcqRel`, so the swap that retires the slot
/// the window claimed next has read that claim, and with it the release
/// before it (with an `Acquire` claim and a `Release` swap the scan may
/// read the count from before the release, and this model fails "store 3
/// would wait").
fn capture_model(writer_first: bool) {
    loom::model(move || {
        let (changes, _) = counted_changes();
        let (price, mut tick) = Latest::new(&changes, 0_u64);
        let (replay, mut publish) = Shared::new(&changes, 0_u64);
        let mut write = move || {
            for k in 1..=3 {
                tick.store(k);
                assert!(publish.free().is_some(), "store {k} would wait");
                publish.store(k);
            }
        };
        let mut window = if writer_first {
            let ui = thread::spawn(move || {
                let mut window = Window::new(changes, price, replay);
                window.frames();
                window
            });
            write();
            ui.join().expect("ui thread")
        } else {
            let writer = thread::spawn(write);
            let mut window = Window::new(changes, price, replay);
            window.frames();
            writer.join().expect("writer");
            window
        };
        window.drain();
        assert_eq!(
            (window.row_price, window.row_replay),
            (3, 3),
            "a store was lost"
        );
    });
}

#[test]
fn a_capture_brings_its_store_and_never_frees_a_held_slot_writer_first() {
    capture_model(true);
}

#[test]
fn a_capture_brings_its_store_and_never_frees_a_held_slot_ui_first() {
    capture_model(false);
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

/// A covered window exposed while a writer's first mark lands. The
/// window's waker reads a cover flag (kui-app's) and wakes only when it
/// is clear. The UI thread clears the flag through `Changes::uncover`,
/// as kui-app's exposure does, then drains as its frame does: the one-load check
/// first (`Rows::take`). The drain takes the mark, or the writer's waker
/// saw the window visible and woke it; never neither, which would leave
/// the summary set with no wake and every later write silent. Run from
/// both ends.
fn exposure_model(writer_first: bool) {
    loom::model(move || {
        let covered = loom::sync::Arc::new(AtomicBool::new(true));
        let wakes = std::sync::Arc::new(AtomicUsize::new(0));
        let changes = {
            let (covered, wakes) = (loom::sync::Arc::clone(&covered), wakes.clone());
            Changes::new(64, move || {
                if !covered.load(loom::sync::atomic::Ordering::Relaxed) {
                    wakes.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        let cell = changes.register();
        let expose = {
            let changes = changes.clone();
            move || {
                changes.uncover(&covered);
                changes.is_changed() && changes.take(|_| {})
            }
        };
        let (took, cell) = if writer_first {
            let ui = thread::spawn(expose);
            cell.set();
            (ui.join().expect("ui thread"), cell)
        } else {
            let writer = thread::spawn(move || {
                cell.set();
                cell
            });
            let took = expose();
            (took, writer.join().expect("writer"))
        };
        let woke = wakes.load(Ordering::SeqCst) == 1;
        assert!(took || woke, "the mark was neither taken nor woken");
        drop(cell);
    });
}

#[test]
fn exposure_never_leaves_a_mark_without_a_wake_writer_first() {
    exposure_model(true);
}

#[test]
fn exposure_never_leaves_a_mark_without_a_wake_ui_first() {
    exposure_model(false);
}

/// A producer pushes three events into an inbox of one; the UI thread
/// drains until it has all three or the producer is done and a drain finds
/// nothing. All three arrive, in order: the full inbox makes the producer
/// wait, and the drain wakes it.
#[test]
fn a_full_inbox_waits_and_loses_nothing() {
    loom::model(|| {
        let (changes, _) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 1, Never);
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
        let (mut inbox, tx) = Inbox::new(&changes, 4, Never);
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

/// A producer pushes while the UI thread drops the inbox's end (a removed
/// state's inbox): the push lands before the close or gets its event
/// back, the inbox stays closed, and its id is freed exactly once, while
/// the producer still holds its end, and not again when it lets go. A
/// push past the closed check may mark the freed id: the one spurious
/// change an id allows.
#[test]
fn a_push_racing_the_inbox_drop_frees_the_id_once() {
    loom::model(|| {
        let (changes, _) = counted_changes();
        let (inbox, tx) = Inbox::new(&changes, 4, Never);
        let id = inbox.id().index() as u32;
        let producer = thread::spawn(move || {
            let pushed = tx.push(1_u32);
            (pushed, tx)
        });
        drop(inbox);
        let (pushed, tx) = producer.join().expect("producer");
        assert!(matches!(pushed, Ok(()) | Err(Closed(1))), "{pushed:?}");
        assert_eq!(tx.push(2), Err(Closed(2)), "closed for good");
        let freed = |changes: &Changes| {
            changes
                .free_ids()
                .0
                .iter()
                .filter(|&&free| free == id)
                .count()
        };
        assert_eq!(freed(&changes), 1, "freed once, the producer holding on");
        drop(tx);
        assert_eq!(freed(&changes), 1, "and not again when it lets go");
    });
}

/// F-798a: two producers block on a full inbox of two (parked: the inbox's
/// lock has no condition variable), and the UI thread drains once, then
/// waits for both. Whether a producer parked before the swap, during it or
/// found room after it, its push lands: the swap unparks every producer
/// listed before it, and one listed after it sees the space epoch moved.
/// A lost wake leaves a producer parked and the join waiting, which loom
/// reports as a deadlock.
#[test]
fn one_drain_wakes_every_producer_parked_on_a_full_inbox() {
    model_counted("inbox park", || {
        let (changes, _) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 2, Never);
        tx.push(10_u32).expect("open");
        tx.push(11).expect("open");
        let producers: Vec<_> = [1_u32, 2]
            .into_iter()
            .map(|event| {
                let tx = tx.clone();
                thread::spawn(move || tx.push(event).expect("open"))
            })
            .collect();
        drop(tx);
        let mut seen = Vec::new();
        inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
        assert_eq!(seen, [10, 11], "the producers wait for the drain");
        for producer in producers {
            producer.join().expect("producer");
        }
        inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
        seen[2..].sort_unstable();
        assert_eq!(seen, [10, 11, 1, 2]);
    });
}

/// F-798a: two producers block on a full inbox of one while the UI thread
/// drains until it has every event. A producer a swap unparks may find the
/// buffer full again (the other took the slot): it lists itself again,
/// under the new epoch, and the next drain wakes it. A lost wake leaves
/// the UI thread draining for ever, which loom stops.
#[test]
fn a_producer_woken_to_a_full_inbox_parks_again() {
    model_counted("inbox re-park", || {
        let (changes, _) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 1, Never);
        tx.push(10_u32).expect("open");
        let producers: Vec<_> = [1_u32, 2]
            .into_iter()
            .map(|event| {
                let tx = tx.clone();
                thread::spawn(move || tx.push(event).expect("open"))
            })
            .collect();
        drop(tx);
        let mut seen = Vec::new();
        while seen.len() < 3 {
            inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
            thread::yield_now();
        }
        for producer in producers {
            producer.join().expect("producer");
        }
        seen[1..].sort_unstable();
        assert_eq!(seen, [10, 1, 2]);
    });
}

/// F-798a: a producer whose thread holds a stale park token (an unpark
/// that woke nothing) blocks on a full inbox: its first park returns at
/// once, finds the space epoch unmoved and parks again, still listed, and
/// the drain wakes it.
#[test]
fn a_stale_park_token_parks_the_producer_again() {
    model_counted("inbox stale token", || {
        let (changes, _) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 1, Never);
        tx.push(10_u32).expect("open");
        let producer = thread::spawn(move || {
            thread::current().unpark();
            tx.push(1).expect("open");
        });
        let mut seen = Vec::new();
        inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
        producer.join().expect("producer");
        inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
        assert_eq!(seen, [10, 1]);
    });
}

/// F-798a: a producer blocks on a full inbox while the UI thread drops the
/// inbox's end. The close unparks it (or it finds the inbox closed) and
/// its push gets its event back; a lost wake leaves the join waiting.
#[test]
fn the_close_wakes_a_producer_parked_on_a_full_inbox() {
    model_counted("inbox park close", || {
        let (changes, _) = counted_changes();
        let (inbox, tx) = Inbox::new(&changes, 1, Never);
        tx.push(0_u32).expect("open");
        let producer = thread::spawn(move || tx.push(1));
        drop(inbox);
        assert_eq!(producer.join().expect("producer"), Err(Closed(1)));
    });
}

/// A model run with its bounds written here, not read from the
/// environment: `preemptions` (`None`: no bound) and `branches`, the most
/// branch points one execution may take (loom's default is 1,000). Prints
/// the interleavings it explored and the time it took, as
/// [`model_counted`] does.
fn model_bounded(
    name: &'static str,
    preemptions: Option<usize>,
    branches: usize,
    model: impl Fn() + Sync + Send + 'static,
) {
    let runs = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&runs);
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = preemptions;
    builder.max_branches = branches;
    let start = std::time::Instant::now();
    builder.check(move || {
        counter.fetch_add(1, Ordering::Relaxed);
        model();
    });
    eprintln!(
        "{name}: {} interleavings in {:?} (preemptions {preemptions:?}, branches {branches})",
        runs.load(Ordering::Relaxed),
        start.elapsed()
    );
}

/// `loom::model`, printing how many interleavings it explored (run with
/// `--nocapture` to see it), so a model that passes is seen to explore.
fn model_counted(name: &'static str, model: impl Fn() + Sync + Send + 'static) {
    let runs = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&runs);
    loom::model(move || {
        counter.fetch_add(1, Ordering::Relaxed);
        model();
    });
    eprintln!("{name}: {} interleavings", runs.load(Ordering::Relaxed));
}

/// Fold an event into the tail when both are of one key, summing.
fn sum_same_key(tail: &mut (u8, u32), new: &mut (u8, u32)) -> bool {
    if tail.0 != new.0 {
        return false;
    }
    tail.1 += new.1;
    true
}

/// Events folded as [`sum_same_key`] folds neighbours: what any merging
/// of a run of pushes must equal, once its own neighbours are folded.
fn folded(events: &[(u8, u32)]) -> Vec<(u8, u32)> {
    let mut out: Vec<(u8, u32)> = Vec::new();
    for &event in events {
        match out.last_mut() {
            Some(last) if last.0 == event.0 => last.1 += event.1,
            _ => out.push(event),
        }
    }
    out
}

/// Push, merge, drain and close. A producer pushes four events, two runs
/// of one key, into an inbox of one that merges at every push (so a merge
/// lands while it is full, and a refused push waits), while the UI thread
/// drains twice and then drops the inbox. The pushes land and then come
/// back closed, never the other way; what was applied, its neighbours
/// folded, is the fold of a prefix of the landed pushes: nothing lost,
/// nothing reordered, nothing merged across keys.
#[test]
fn merging_pushes_drains_and_the_close_lose_and_reorder_nothing() {
    model_counted("merge, drain and close", || {
        const PUSHES: [(u8, u32); 4] = [(1, 1), (1, 2), (2, 4), (2, 8)];
        let (changes, _) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 1, Tail(sum_same_key));
        let producer = thread::spawn(move || {
            PUSHES
                .iter()
                .map(|&event| tx.push(event).is_ok())
                .collect::<Vec<_>>()
        });
        let mut seen = Vec::new();
        for _ in 0..2 {
            inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
            thread::yield_now();
        }
        drop(inbox);
        let landed = producer.join().expect("producer");
        let ok = landed.iter().take_while(|&&ok| ok).count();
        assert!(
            landed[ok..].iter().all(|&ok| !ok),
            "closed for good: {landed:?}"
        );
        let applied = folded(&seen);
        assert!(
            (0..=ok).any(|j| folded(&PUSHES[..j]) == applied),
            "applied {seen:?}, landed {landed:?}"
        );
    });
}

/// A push woken by a drain offers its event to the merge again, against
/// the tail it finds then. The inbox of one holds an event of key 1; two
/// producers push events of key 2 while the UI thread drains once. Both
/// may be refused and wait (the tail is key 1), or one may push after the
/// drain; either way the first to land takes the slot and the other,
/// woken or not, folds into it. A push that offered only before waiting
/// would wait again for a drain that never comes: loom reports the
/// deadlock.
#[test]
fn a_push_woken_by_a_drain_merges_into_a_newer_tail() {
    model_counted("re-offer after a wake", || {
        let (changes, _) = counted_changes();
        let (mut inbox, tx) = Inbox::new(&changes, 1, Tail(sum_same_key));
        tx.push((1, 1)).expect("open");
        let second = tx.clone();
        let a = thread::spawn(move || tx.push((2, 2)).expect("open"));
        let b = thread::spawn(move || second.push((2, 4)).expect("open"));
        let mut seen = Vec::new();
        inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
        a.join().expect("producer a");
        b.join().expect("producer b");
        inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
        assert_eq!(seen, [(1, 1), (2, 6)]);
    });
}

/// Wakes a parked loom thread.
struct Unpark(thread::Thread);

impl std::task::Wake for Unpark {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.unpark();
    }
}

/// A non-blocking push into a full inbox, then its waker. The inbox of
/// one holds an event; a producer's `try_push` finds it full (or already
/// drained), registers its waker through `poll_space` and parks until
/// woken, while the UI thread drains once (or drops the inbox). The drain
/// (or the drop) wakes it: a lost wake leaves it parked and loom reports
/// the deadlock. After a drain the event lands; after a drop it comes
/// back closed.
fn waker_model(drop_it: bool) {
    model_counted(
        if drop_it {
            "waker, drop"
        } else {
            "waker, drain"
        },
        move || {
            let (changes, _) = counted_changes();
            let (mut inbox, tx) = Inbox::new(&changes, 1, Never);
            tx.push(1_u32).expect("open");
            let producer = thread::spawn(move || {
                let waker = std::task::Waker::from(std::sync::Arc::new(Unpark(thread::current())));
                let mut cx = std::task::Context::from_waker(&waker);
                let mut event = 2;
                loop {
                    match tx.try_push(event) {
                        Ok(()) => return Ok(()),
                        Err(TryPushError::Closed(event)) => return Err(event),
                        Err(TryPushError::Full(refused)) => event = refused,
                    }
                    while tx.poll_space(&mut cx).is_pending() {
                        thread::park();
                    }
                }
            });
            if drop_it {
                drop(inbox);
                assert_eq!(producer.join().expect("producer"), Err(2));
            } else {
                let mut seen = Vec::new();
                inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
                assert_eq!(producer.join().expect("producer"), Ok(()));
                inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
                assert_eq!(seen, [1, 2]);
            }
        },
    );
}

#[test]
fn a_drain_wakes_the_producer_a_full_try_push_left_waiting() {
    waker_model(false);
}

#[test]
fn the_drop_wakes_the_producer_a_full_try_push_left_waiting() {
    waker_model(true);
}

/// The latest map across threads. A writer sets key 0, key 1, then key 1
/// again while the UI thread takes the changed bits and, each time the
/// map is reported, drains one key (so key 1 is handed back to the
/// writers' half while they may be rewriting it), twice. A key's applied values never
/// go back; once the writer is done, a value not yet applied has the
/// map's bit and the summary set (the one wake per burst, and the map's
/// own mark after a hand-back, were not lost), and a last drain ends on
/// each key's last value.
#[test]
fn a_latest_map_write_is_never_left_without_its_wake() {
    model_counted("latest map wake", || {
        let (changes, wakes) = counted_changes();
        let (mut map, tx) = LatestMap::<u8, u32>::new(&changes, 2, 0);
        let id = map.id();
        let writer = thread::spawn(move || {
            tx.set(0, 1).expect("open");
            tx.set(1, 2).expect("open");
            tx.set(1, 3).expect("open");
        });
        let mut last = [0_u32; 2];
        let drain = |map: &mut LatestMap<u8, u32>, last: &mut [u32; 2], budget| {
            map.drain(budget, |key, value| {
                assert!(value > last[usize::from(key)], "key {key} went back");
                last[usize::from(key)] = value;
            });
        };
        for _ in 0..2 {
            let mut reported = false;
            changes.take(|cell| reported |= cell == id);
            if reported {
                drain(&mut map, &mut last, Budget::events(1));
            }
        }
        writer.join().expect("writer");
        if last != [1, 3] {
            assert!(changes.is_changed(), "a write waits with no wake");
            let mut reported = false;
            changes.take(|cell| reported |= cell == id);
            assert!(reported, "a write waits with no bit");
        }
        drain(&mut map, &mut last, Budget::UNLIMITED);
        assert_eq!(last, [1, 3], "a hand-back overwrote a newer write");
        assert!(wakes.load(Ordering::SeqCst) >= 1);
    });
}

/// F-798c: a `set_all` of three pairs takes two holds (pages of two in
/// the models) while the UI thread takes the changed bits and drains when
/// the map is reported, twice. Where the drain finds the lock held, it
/// counts itself in and the writer's next page stands aside until it has
/// had the lock. A key's applied values never go back; each page marks
/// the map if it is the first write since a drain, so once the writer is
/// done a value not yet applied has the map's bit and the summary set; a
/// last drain ends on each key's last value.
#[test]
fn a_paged_set_all_racing_the_drain_ends_on_each_keys_last_value() {
    model_counted("latest map pages", || {
        let (changes, _) = counted_changes();
        let (mut map, tx) = LatestMap::<u8, u32>::new(&changes, 2, 0);
        let id = map.id();
        let writer = thread::spawn(move || {
            tx.set_all(&[(0, 1), (1, 2), (0, 3)]).expect("open");
        });
        let mut last = [0_u32; 2];
        let drain = |map: &mut LatestMap<u8, u32>, last: &mut [u32; 2]| {
            map.drain(Budget::UNLIMITED, |key, value| {
                assert!(value > last[usize::from(key)], "key {key} went back");
                last[usize::from(key)] = value;
            });
        };
        for _ in 0..2 {
            let mut reported = false;
            changes.take(|cell| reported |= cell == id);
            if reported {
                drain(&mut map, &mut last);
            }
        }
        writer.join().expect("writer");
        if last != [3, 2] {
            assert!(changes.is_changed(), "a page waits with no wake");
            let mut reported = false;
            changes.take(|cell| reported |= cell == id);
            assert!(reported, "a page waits with no bit");
        }
        drain(&mut map, &mut last);
        assert_eq!(last, [3, 2]);
    });
}

/// A write racing the latest map's drop (a removed state's map): it lands
/// before the close or gets its value back, the map stays closed, and its
/// id is freed exactly once, while the writer still holds its end, and
/// not again when it lets go.
#[test]
fn a_map_write_racing_the_drop_frees_the_id_once() {
    model_counted("map close", || {
        let (changes, _) = counted_changes();
        let (map, tx) = LatestMap::<u8, u32>::new(&changes, 2, 0);
        let id = map.id().index() as u32;
        let writer = thread::spawn(move || {
            let written = tx.set(0, 1);
            (written, tx)
        });
        drop(map);
        let (written, tx) = writer.join().expect("writer");
        assert!(matches!(written, Ok(()) | Err(Closed(1))), "{written:?}");
        assert_eq!(tx.set(1, 2), Err(Closed(2)), "closed for good");
        let freed = |changes: &Changes| {
            changes
                .free_ids()
                .0
                .iter()
                .filter(|&&free| free == id)
                .count()
        };
        assert_eq!(freed(&changes), 1, "freed once, the writer holding on");
        drop(tx);
        assert_eq!(freed(&changes), 1, "and not again when it lets go");
    });
}

/// The pairing for one cell shape: a cell made for windows A and B, read
/// in B through a subscription made while a writer stores. Either B's read
/// sees the store, or the store marked B after B's take: a window that
/// subscribes never misses a store for good. Run from both ends.
fn subscribe_model<C, W>(
    writer_first: bool,
    make: fn(&Changes) -> (C, W),
    subscribe: fn(&C, &Changes) -> C,
    store: fn(&mut W),
    read: fn(&C) -> u64,
) where
    C: Send + 'static,
    W: Send + 'static,
{
    loom::model(move || {
        let (a, _) = counted_changes();
        let (b, _) = counted_changes();
        let (cell, mut tx) = make(&a);
        let late = move || {
            let in_b = subscribe(&cell, &b);
            b.take(|_| {});
            let seen = read(&in_b);
            (seen, in_b, b)
        };
        let (seen, in_b, b) = if writer_first {
            let window = thread::spawn(late);
            store(&mut tx);
            window.join().expect("window b")
        } else {
            let writer = thread::spawn(move || store(&mut tx));
            let late = late();
            writer.join().expect("writer");
            late
        };
        let marked = b.take(|_| {});
        assert!(
            seen == 1 || marked,
            "B subscribed, read {seen}, and the store never marked it"
        );
        drop(in_b);
    });
}

#[test]
fn a_late_subscription_sees_the_store_or_its_mark_latest_one_word() {
    for writer_first in [true, false] {
        subscribe_model(
            writer_first,
            |a| Latest::with_windows(a, 2, 0_u64),
            |cell, b| cell.subscribe(b).expect("a free slot"),
            |tx| assert!(tx.store(1)),
            Latest::read_now,
        );
    }
}

#[test]
fn a_late_subscription_sees_the_store_or_its_mark_latest_three_words() {
    for writer_first in [true, false] {
        subscribe_model(
            writer_first,
            |a| Latest::with_windows(a, 2, [0_u64; 3]),
            |cell, b| cell.subscribe(b).expect("a free slot"),
            |tx| assert!(tx.store([1; 3])),
            |cell| {
                let words = cell.read_now();
                assert!(words.iter().all(|w| *w == words[0]), "torn: {words:?}");
                words[0]
            },
        );
    }
}

#[test]
fn a_late_subscription_sees_the_store_or_its_mark_shared() {
    for writer_first in [true, false] {
        subscribe_model(
            writer_first,
            |a| Shared::with_windows(a, 2, 0_u64),
            |cell, b| cell.subscribe(b).expect("a free slot"),
            |tx| assert!(tx.store(1)),
            |cell| *cell.claim_now(),
        );
    }
}

/// Slot reuse across three threads: a writer stores while window B's
/// last handle drops on another thread and the UI thread runs B's frame
/// (its take, then, when it took a change, its drain), then subscribes
/// window C (which reclaims B's slot once it is released). Once all are
/// done, B runs a second frame only if it was woken again. loom fails the
/// model if a slot's mark is rewritten while the writer reads it; at the
/// end B's ids hold no duplicate (no id freed twice), B's one id is free (a
/// drop the first frame missed woke the second), and C can subscribe.
#[test]
fn a_reclaimed_slot_is_never_rewritten_under_the_writer() {
    loom::model(|| {
        let (a, _) = counted_changes();
        let (b, _) = counted_changes();
        let (c, _) = counted_changes();
        assert!(b.attach_rows(), "B has a drain");
        let (cell, mut tx) = Latest::with_windows(&a, 2, 0_u64);
        let in_b = cell.subscribe(&b).expect("a free slot");
        let writer = thread::spawn(move || {
            tx.store(1);
        });
        let dropper = thread::spawn(move || drop(in_b));
        // As `Rows::take`: the drain only after a take that took a change.
        let frame = |b: &Changes| {
            if b.is_changed() && b.take(|_| {}) {
                b.drain_retired(&mut Vec::new(), |_| {});
            }
        };
        frame(&b);
        let in_c = cell.subscribe(&c);
        writer.join().expect("writer");
        dropper.join().expect("dropper");
        if b.is_changed() {
            frame(&b);
        }
        let (mut free, made) = b.free_ids();
        let ids = free.len();
        free.dedup();
        assert_eq!(free.len(), ids, "an id was freed twice");
        assert_eq!((ids, made), (1, 1), "B's one id is free");
        if in_c.is_err() {
            assert!(cell.subscribe(&c).is_ok(), "the released slot is reclaimed");
        }
    });
}

/// A revival across B's drain: B's last handle drops on another thread,
/// which then subscribes B again (reviving the slot with its id, or taking
/// a new one once the drain released it) and drops that too, while the UI
/// thread runs B's frame. Then window C subscribes (reclaiming the slot if
/// it is released) and drops at once, and B and C each run a frame. A
/// retire entry from before the revival must release nothing: no id is
/// freed twice, every id B and C took is free, and C can subscribe again.
#[test]
fn a_revival_across_the_drain_never_frees_an_id_twice() {
    loom::model(|| {
        let (a, _) = counted_changes();
        let (b, _) = counted_changes();
        let (c, _) = counted_changes();
        assert!(b.attach_rows() && c.attach_rows(), "B and C have drains");
        let (cell, _tx) = Latest::with_windows(&a, 2, 0_u64);
        let in_b = cell.subscribe(&b).expect("a free slot");
        let (again, b_there) = (cell.clone(), b.clone());
        let dropper = thread::spawn(move || {
            drop(in_b);
            drop(again.subscribe(&b_there));
        });
        // As `Rows::take`: the drain only after a take that took a change.
        let frame = |window: &Changes| {
            if window.is_changed() && window.take(|_| {}) {
                window.drain_retired(&mut Vec::new(), |_| {});
            }
        };
        frame(&b);
        dropper.join().expect("dropper");
        drop(cell.subscribe(&c));
        frame(&b);
        frame(&c);
        for (window, name) in [(&b, "B"), (&c, "C")] {
            let (mut free, made) = window.free_ids();
            let ids = free.len();
            free.dedup();
            assert_eq!(free.len(), ids, "{name}: an id was freed twice");
            assert_eq!(ids, made as usize, "{name}: an id it took is not free");
        }
        // A retire entry left in a list would keep its window alive through
        // the slot's mark (loom reports the leak), so C drains its last.
        let again = cell.subscribe(&c);
        assert!(again.is_ok(), "the slot is released");
        drop(again);
        frame(&c);
    });
}

/// What a recording sink was given, in a std lock loom does not see.
type HostLog = std::sync::Arc<std::sync::Mutex<Vec<(u64, Result<HostReply, HostError>)>>>;

/// A reply sink that records its answer under its tag.
struct HostRecord(u64, HostLog);

impl ReplySink for HostRecord {
    fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
        self.1.lock().unwrap().push((self.0, result));
    }
}

fn host_job(tag: u64, log: &HostLog) -> HostJob {
    HostJob::new(
        Activate.into(),
        Some(Box::new(HostRecord(tag, std::sync::Arc::clone(log)))),
    )
}

fn host_cancel(ticket: Ticket) -> HostJob {
    HostJob::new(
        HostRequest::Cancel {
            ticket,
            on: Executor::Main,
            wakes: false,
        },
        None,
    )
}

/// The UI thread queues A, a cancel of A and B while the hand-off takes
/// twice; a last take once quiet gets the rest. The cancel either found A
/// still queued (A never leaves and answers nothing) or follows it in the
/// taken order; B leaves last; nothing is taken twice or lost, the flag
/// is clear once all is taken, and each job answers once.
#[test]
fn host_outbox_cancel_removes_or_follows_its_request() {
    loom::model(|| {
        let log = HostLog::default();
        let outbox = loom::sync::Arc::new(HostOutbox::new());
        let (a, b) = (host_job(1, &log), host_job(2, &log));
        let (ta, tb) = (a.ticket, b.ticket);
        let ui = {
            let outbox = loom::sync::Arc::clone(&outbox);
            thread::spawn(move || {
                assert!(outbox.push_with(|jobs| a.queue_into(jobs)));
                assert!(outbox.push_with(|jobs| host_cancel(ta).queue_into(jobs)));
                assert!(outbox.push_with(|jobs| b.queue_into(jobs)));
            })
        };
        let mut taken = Vec::new();
        for _ in 0..2 {
            if outbox.is_waiting() {
                outbox.take_into(&mut taken);
            }
        }
        ui.join().expect("ui thread");
        outbox.take_into(&mut taken);
        assert!(!outbox.is_waiting(), "all taken");
        let at = |ticket| taken.iter().position(|job: &HostJob| job.ticket == ticket);
        let cancel_at = taken.iter().position(
            |job| matches!(job.request, HostRequest::Cancel { ticket, .. } if ticket == ta),
        );
        let ran_a = match (at(ta), cancel_at) {
            (Some(a), Some(cancel)) => {
                assert!(a < cancel, "the cancel follows its request");
                true
            }
            (None, None) => false,
            other => panic!("a cancel without its request, or the reverse: {other:?}"),
        };
        assert_eq!(at(tb), Some(taken.len() - 1), "B leaves last");
        for job in taken {
            job.answer(Ok(HostReply::Done));
        }
        let mut answered: Vec<u64> = log.lock().unwrap().iter().map(|(tag, _)| *tag).collect();
        answered.sort_unstable();
        assert_eq!(answered, if ran_a { vec![1, 2] } else { vec![2] });
    });
}

/// A push races the close: a refused push makes no job (it is made inside
/// the push), and an accepted one is answered `Closed` by the close or
/// taken by the hand-off, never both, never lost.
#[test]
fn host_outbox_close_racing_a_push_answers_each_job_once() {
    loom::model(|| {
        let log = HostLog::default();
        let outbox = loom::sync::Arc::new(HostOutbox::new());
        let ui = {
            let (outbox, log) = (loom::sync::Arc::clone(&outbox), std::sync::Arc::clone(&log));
            thread::spawn(move || outbox.push_with(|jobs| host_job(1, &log).queue_into(jobs)))
        };
        let mut taken = Vec::new();
        outbox.take_into(&mut taken);
        outbox.close();
        let pushed = ui.join().expect("ui thread");
        assert!(outbox.is_closed() && !outbox.is_waiting());
        let took = !taken.is_empty();
        for job in taken {
            job.answer(Ok(HostReply::Done));
        }
        let answers = std::mem::take(&mut *log.lock().unwrap());
        match (pushed, took) {
            (false, _) => assert!(answers.is_empty(), "a refused push makes no job"),
            (true, true) => assert_eq!(answers, [(1, Ok(HostReply::Done))]),
            (true, false) => assert_eq!(answers, [(1, Err(HostError::Closed))]),
        }
    });
}

/// A writer writes a row twice while the UI thread shows it in a slot
/// (the window moving onto it) and drains once if the table is reported.
/// Once the writer is done, the slot shows the last row or the table's bit
/// is set (the wake that brings it was not lost), and a last drain ends on
/// the last row: the slot's key and its copy are taken under one lock, so
/// a write lands in the copy or sees the slot.
#[test]
fn a_slot_assigned_while_its_row_is_written_never_misses_the_newest() {
    model_counted("row table assign", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(0).expect("room");
        let writer = thread::spawn(move || {
            tx.upsert(key, 1).expect("open");
            tx.upsert(key, 2).expect("open");
            tx
        });
        let mut shown = u32::MAX;
        slots
            .assign(&[(0, key)], |_, row| shown = *row)
            .expect("known");
        if changes.take(|_| {}) {
            feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        }
        let _tx = writer.join().expect("writer");
        assert!(
            shown == 2 || changes.take(|_| {}),
            "the slot shows {shown} with no wake to follow"
        );
        feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        assert_eq!(shown, 2);
    });
}

/// Two writers write one shown key while the UI thread drains and the
/// worker takes, once each, racing them. Once both are done: the slot
/// shows the table's row or a wake waits for it, and after a last drain
/// and take, the slot, the worker's mirror and the table hold one row:
/// each write marks the slot and the worker in the lock that stores it.
#[test]
fn two_writers_leave_the_slot_and_the_worker_on_one_row() {
    model_counted("row table two writers", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            mut worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(0).expect("room");
        let (mut shown, mut mirror) = (u32::MAX, u32::MAX);
        slots
            .assign(&[(0, key)], |_, row| shown = *row)
            .expect("known");
        let writers: Vec<_> = (1..=2)
            .map(|value| {
                let tx = tx.clone();
                thread::spawn(move || tx.upsert(key, value).expect("open"))
            })
            .collect();
        worker.take(|_, row| mirror = *row.expect("live"));
        if changes.take(|_| {}) {
            feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        }
        for writer in writers {
            writer.join().expect("writer");
        }
        let last = tx.get(key).expect("live");
        assert!(
            shown == last || changes.take(|_| {}),
            "the slot shows {shown}, the table {last}, with no wake"
        );
        feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        worker.take(|_, row| mirror = *row.expect("live"));
        assert_eq!((shown, mirror), (last, last));
    });
}

/// The asides a single-row model's runs took, over its runs: the sums of
/// the counts, and the most yields one run made for a single-row write and
/// for a UI end.
#[derive(Default)]
struct Asides {
    counted_in: AtomicUsize,
    gave_up: AtomicUsize,
    most_single_yields: AtomicUsize,
    handed_off: AtomicUsize,
    most_ui_yields: AtomicUsize,
    ui_capped: AtomicUsize,
}

impl Asides {
    fn add(&self, counts: AsideCounts) {
        self.counted_in
            .fetch_add(counts.counted_in, Ordering::Relaxed);
        self.gave_up.fetch_add(counts.gave_up, Ordering::Relaxed);
        self.most_single_yields
            .fetch_max(counts.single_yields, Ordering::Relaxed);
        self.handed_off
            .fetch_add(counts.handed_off, Ordering::Relaxed);
        self.most_ui_yields
            .fetch_max(counts.ui_yields, Ordering::Relaxed);
        self.ui_capped
            .fetch_add(counts.ui_capped, Ordering::Relaxed);
    }

    /// Print the tally; the counts come back with the most yields a run in
    /// the yields' places.
    fn print(&self, name: &str) -> AsideCounts {
        let read = AsideCounts {
            counted_in: self.counted_in.load(Ordering::Relaxed),
            gave_up: self.gave_up.load(Ordering::Relaxed),
            single_yields: self.most_single_yields.load(Ordering::Relaxed),
            handed_off: self.handed_off.load(Ordering::Relaxed),
            ui_yields: self.most_ui_yields.load(Ordering::Relaxed),
            ui_capped: self.ui_capped.load(Ordering::Relaxed),
        };
        eprintln!(
            "{name}: {} single-row calls counted in, {} asides gave up, {} ended at a \
             hand-off; at most {} yields a run for a single-row write and {} for a UI end; {} \
             UI asides capped",
            read.counted_in,
            read.gave_up,
            read.handed_off,
            read.single_yields,
            read.ui_yields,
            read.ui_capped
        );
        read
    }
}

/// The bulk writes' rows: two pages (a page and one). The models read back
/// the first and each page's last (a read a key would cost loom branches
/// past its bound). The row table's pages, chunks and looks are scaled
/// down under loom (`PAGE` and `CHUNK` 8, `LOOK` 2).
const BULK: usize = PAGE + 1;

/// A chunk's keys, as a slice length.
const CHUNK_KEYS: usize = CHUNK as usize;

/// The single-row models' bounds, written here: the gate's preemption
/// bound, and loom's default branch bound (1,000 a run), which their
/// longest runs fit; an aside that never ended would pass it and fail the
/// model.
const SINGLE_BRANCHES: usize = 1_000;

/// A table of [`BULK`] keys for the bulk write, and `singles` keys for
/// single-row writes, all of row 0.
fn single_row_table(changes: &Changes, singles: usize) -> (RowTable<u32>, Vec<u32>, Vec<u32>) {
    let table = RowTable::<u32>::new(changes, Capacity::new(BULK as u32 + 2, BULK as u32 + 2), 1);
    let single: Vec<u32> = (0..singles)
        .map(|_| table.tx.insert(0).expect("room"))
        .collect();
    let mut keys = Vec::new();
    table.tx.extend(&[0; BULK], &mut keys).expect("room");
    (table, single, keys)
}

/// Single-row writes beside a bulk writer. Two writers each upsert one key
/// while a third pages `upsert_all` over two pages of other keys, every
/// single-row call taking the counted path (without that, this model's
/// holds gave loom's search no point at which a `try_lock` met a held
/// lock: 0 count-ins in 1,841 runs): none deadlocks (loom fails a model in
/// which every thread blocks), a bulk holder's aside for a waiting single
/// write ends (one that never did would pass the branch bound), the
/// waiting count ends at zero, and each key ends on its own write.
/// Positive controls: some run's bulk holder stood aside for a waiting
/// single write, and some run's aside ended at a hand-off (a counted write
/// got the lock).
#[test]
fn two_single_writers_beside_a_bulk_writer() {
    let asides = std::sync::Arc::new(Asides::default());
    let seen = std::sync::Arc::clone(&asides);
    model_bounded(
        "row table two single writers",
        Some(3),
        SINGLE_BRANCHES,
        move || {
            let (changes, _) = counted_changes();
            let (table, singles, keys) = single_row_table(&changes, 2);
            let RowTable {
                tx,
                feed: _feed,
                worker: _worker,
                ..
            } = table;
            tx.count_every_single();
            let writers: Vec<_> = singles
                .iter()
                .enumerate()
                .map(|(at, &key)| {
                    let tx = tx.clone();
                    thread::spawn(move || tx.upsert(key, 10 + at as u32).expect("open"))
                })
                .collect();
            let bulk = {
                let (tx, keys) = (tx.clone(), keys.clone());
                thread::spawn(move || {
                    let pairs: Vec<(u32, u32)> = keys.iter().map(|&key| (key, 7)).collect();
                    tx.upsert_all(&pairs).expect("open");
                })
            };
            for writer in writers {
                writer.join().expect("single writer");
            }
            bulk.join().expect("bulk writer");
            // Read before the gets below, which count in too.
            let asides = tx.asides();
            assert_eq!(tx.waiting(), (0, 0));
            assert_eq!(tx.get(singles[0]), Some(10));
            assert_eq!(tx.get(singles[1]), Some(11));
            for key in [keys[0], keys[PAGE - 1], keys[BULK - 1]] {
                assert_eq!(tx.get(key), Some(7));
            }
            seen.add(asides);
        },
    );
    let read = asides.print("row table two single writers");
    assert!(
        read.single_yields > 0,
        "no run's bulk holder stood aside for a single write"
    );
    assert!(read.handed_off > 0, "no run's aside ended at a hand-off");
}

/// A single-row write beside a UI end: one writer upserts a key while the
/// UI thread nudges, so the write stands aside while the UI end waits (the
/// UI end's count has no cap). Neither deadlocks, both waiting counts end
/// at zero, and the key ends on its write. Positive controls: some run's
/// single write stood aside for the UI end, and some run's `try_lock`
/// met the held lock and counted in (the path the other single-row
/// models force). The three together:
/// `a_single_writer_a_bulk_writer_and_a_ui_end`.
#[test]
fn a_single_writer_beside_a_ui_end() {
    let asides = std::sync::Arc::new(Asides::default());
    let seen = std::sync::Arc::clone(&asides);
    model_bounded(
        "row table a single writer and a UI end",
        Some(3),
        SINGLE_BRANCHES,
        move || {
            let (changes, _) = counted_changes();
            let RowTable {
                tx,
                feed: _feed,
                worker: _worker,
                ..
            } = RowTable::<u32>::new(&changes, Capacity::new(2, 2), 1);
            let key = tx.insert(0).expect("room");
            let writer = {
                let tx = tx.clone();
                thread::spawn(move || tx.upsert(key, 10).expect("open"))
            };
            tx.nudge();
            writer.join().expect("single writer");
            assert_eq!(tx.waiting(), (0, 0));
            assert_eq!(tx.get(key), Some(10));
            seen.add(tx.asides());
        },
    );
    let read = asides.print("row table a single writer and a UI end");
    assert!(
        read.ui_yields > 0,
        "no run's single write stood aside for the UI end"
    );
    assert!(read.counted_in > 0, "no run's single write counted in");
}

/// A single-row write, a bulk writer and a UI end at once: one writer
/// upserts a key, counted in, while a second pages `upsert_all` over two
/// pages of other keys and the UI thread nudges. The bulk writer stands
/// aside for both, the single write for the UI end. The writers' asides
/// for the UI end are capped here (`RowTableTx::cap_ui_aside`, at
/// `SINGLE_ASIDE` yields): uncapped, loom's search hands the two writers'
/// yields back and forth without end (a switch away from a yielding
/// thread spends no preemption) and passes the branch bound with the
/// scaled pages too, while a real UI end waiting for a lock no writer
/// holds runs. The capped aside's yields only read the count, so the
/// model's orderings include every uncapped one, and more (a writer that
/// passed its check before the count rose). What it checks, over that
/// superset: safety (every key ends on its write), no deadlock (loom
/// fails a model in which every thread blocks), and both waiting counts
/// back at zero. What it does not: that a UI end's aside ends with all
/// three threads present. The pairwise models carry that, with the
/// argument that nothing holds the lock on a spinning writer's behalf and
/// a holder lets it go within `LOOK` rows (ruling 5 as amended
/// 2026-12-10, lane-D UI-lock council). Positive controls: some run's
/// writer stood aside for the UI end, some run's bulk writer for the
/// single write, some run's bulk aside ended at a hand-off, and some
/// run's cap ended a UI aside.
#[test]
fn a_single_writer_a_bulk_writer_and_a_ui_end() {
    let asides = std::sync::Arc::new(Asides::default());
    let seen = std::sync::Arc::clone(&asides);
    model_bounded(
        "row table a single writer, a bulk writer and a UI end",
        Some(3),
        SINGLE_BRANCHES,
        move || {
            let (changes, _) = counted_changes();
            let (table, singles, keys) = single_row_table(&changes, 1);
            let RowTable {
                tx,
                feed: _feed,
                worker: _worker,
                ..
            } = table;
            tx.count_every_single();
            tx.cap_ui_aside();
            let single = {
                let tx = tx.clone();
                let key = singles[0];
                thread::spawn(move || tx.upsert(key, 10).expect("open"))
            };
            let bulk = {
                let (tx, keys) = (tx.clone(), keys.clone());
                thread::spawn(move || {
                    let pairs: Vec<(u32, u32)> = keys.iter().map(|&key| (key, 7)).collect();
                    tx.upsert_all(&pairs).expect("open");
                })
            };
            tx.nudge();
            single.join().expect("single writer");
            bulk.join().expect("bulk writer");
            // Read before the gets below, which count in too.
            let asides = tx.asides();
            assert_eq!(tx.waiting(), (0, 0));
            assert_eq!(tx.get(singles[0]), Some(10));
            for key in [keys[0], keys[PAGE - 1], keys[BULK - 1]] {
                assert_eq!(tx.get(key), Some(7));
            }
            seen.add(asides);
        },
    );
    let read = asides.print("row table a single writer, a bulk writer and a UI end");
    assert!(
        read.ui_yields > 0,
        "no run's writer stood aside for the UI end"
    );
    assert!(
        read.single_yields > 0,
        "no run's bulk writer stood aside for the single write"
    );
    assert!(
        read.handed_off > 0,
        "no run's bulk aside ended at a hand-off"
    );
    assert!(read.ui_capped > 0, "no run's cap ended a UI aside");
}

/// A bulk writer's aside for single-row writes is capped: with the count
/// held up by hand (a write that waits and never gets the lock), a
/// two-page `upsert_all` ends, each page having given up its aside after
/// its few yields (none ends at a hand-off: none is served). One thread,
/// so one run: with no cap, its yields would pass the branch bound.
#[test]
fn a_bulk_writer_gives_up_its_aside_to_a_count_that_stays_up() {
    model_bounded(
        "row table an aside that gives up",
        Some(3),
        SINGLE_BRANCHES,
        || {
            let (changes, _) = counted_changes();
            let (table, _, keys) = single_row_table(&changes, 0);
            let RowTable {
                tx,
                feed: _feed,
                worker: _worker,
                ..
            } = table;
            tx.count_single(true);
            let pairs: Vec<(u32, u32)> = keys.iter().map(|&key| (key, 7)).collect();
            tx.upsert_all(&pairs).expect("open");
            tx.count_single(false);
            let counts = tx.asides();
            assert_eq!(
                (counts.gave_up, counts.handed_off),
                (2, 0),
                "one give-up a page"
            );
            for key in [keys[0], keys[PAGE - 1], keys[BULK - 1]] {
                assert_eq!(tx.get(key), Some(7));
            }
        },
    );
}

/// The worker's wait across threads. The worker waits and takes until the
/// table closes, while the UI thread writes a row, nudges and then drops
/// the table's drain. The worker never sleeps through a write, a nudge or
/// the close (loom fails a model in which every thread blocks), and its
/// mirror ends on the last row.
#[test]
fn the_workers_wait_never_sleeps_through_a_write_or_the_close() {
    model_counted("row table wait", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed,
            slots: _slots,
            mut worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(0).expect("room");
        let reader = thread::spawn(move || {
            let mut mirror = u32::MAX;
            while worker.wait() {
                worker.take(|_, row| mirror = *row.expect("live"));
            }
            worker.take(|_, row| mirror = *row.expect("live"));
            mirror
        });
        tx.upsert(key, 1).expect("open");
        tx.nudge();
        drop(feed);
        assert_eq!(reader.join().expect("worker"), 1);
    });
}

/// A removal racing the worker's take. The worker took a key live; a
/// writer writes it and removes it while the worker takes twice. The
/// worker frees the key once it reported it, and takes once more after.
/// The removal reaches the worker exactly once, as `None` (the batch's
/// copy moves it on from removed), and a bit the removal left behind
/// reports nothing, whether the key is dropped or already free.
#[test]
fn a_removal_racing_the_workers_take_is_reported_once() {
    model_counted("row table removal", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(0).expect("room");
        worker.take(|_, _| {});
        let writer = thread::spawn(move || {
            tx.upsert(key, 1).expect("open");
            tx.remove(key).expect("live");
            tx
        });
        let mut nones = 0;
        for _ in 0..2 {
            worker.take(|_, row| nones += usize::from(row.is_none()));
        }
        let _tx = writer.join().expect("writer");
        let freed = nones == 1;
        if freed {
            worker.free(&[key]).expect("taken");
        }
        worker.take(|_, row| nones += usize::from(row.is_none()));
        assert_eq!(nones, 1, "the removal reached the worker {nones} times");
        if !freed {
            worker.free(&[key]).expect("taken");
        }
    });
}

/// The worker frees a taken removal, and a writer hands the key out again
/// while the worker takes. The worker never sees the old removal again:
/// it gets the key's new row, once, in this take or the next.
#[test]
fn a_reuse_racing_the_workers_take_reports_only_the_new_row() {
    model_counted("row table free", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(0).expect("room");
        tx.remove(key).expect("live");
        worker.take(|_, row| assert!(row.is_none()));
        worker.free(&[key]).expect("taken");
        let writer = thread::spawn(move || {
            assert_eq!(tx.insert(5), Ok(key), "the freed key again");
            tx
        });
        let mut seen = Vec::new();
        worker.take(|k, row| seen.push((k, row.copied())));
        let _tx = writer.join().expect("writer");
        worker.take(|k, row| seen.push((k, row.copied())));
        assert_eq!(seen, [(key, Some(5))]);
    });
}

/// The worker frees a removed key a slot shows while the UI thread moves
/// the slot off it. In either order the key ends free once (one insert
/// takes it, the next finds no room) and the slot shows nothing: freed by
/// the worker once unshown, or by the move once freeing.
#[test]
fn a_worker_free_racing_the_slots_move_frees_once() {
    model_counted("row table free and move", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            mut worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(0).expect("room");
        slots.assign(&[(0, key)], |_, _| {}).expect("live");
        tx.remove(key).expect("live");
        worker.take(|_, row| assert!(row.is_none()));
        let ui = thread::spawn(move || {
            slots.assign(&[(0, NO_ROW)], |_, _| {}).expect("none");
            slots
        });
        worker.free(&[key]).expect("taken");
        let slots = ui.join().expect("ui");
        assert_eq!(slots.key(0), None);
        assert_eq!(tx.insert(5), Ok(key), "freed");
        assert_eq!(tx.insert(6), Err(RowError::Full), "freed once");
    });
}

/// The drain's carry racing a writer. Seventeen shown slots are dirty; the
/// UI thread drains with a timed budget already spent (it applies
/// `Budget::CLOCK_EVERY`, 16, then carries the 17th, with no lock) while a
/// writer writes the 17th slot's key. Once the writer is done, the slots
/// show the table's rows or the table's bit is set (the carry and the
/// write both keep the wake), and a last drain ends on the table's rows,
/// the 17th slot applied once.
#[test]
fn the_carry_racing_a_writer_keeps_the_newest_and_its_wake() {
    const SHOWN: usize = 17;
    model_counted("row table carry", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(17, 17), 17);
        let mut pairs = [(0, 0); SHOWN];
        for (slot, pair) in pairs.iter_mut().enumerate() {
            *pair = (slot as u32, tx.insert(0).expect("room"));
        }
        let mut shown = [u32::MAX; SHOWN];
        slots
            .assign(&pairs, |slot, row| shown[slot as usize] = *row)
            .expect("known");
        for &(_, key) in &pairs {
            tx.upsert(key, 1).expect("open");
        }
        changes.take(|_| {});
        let last = pairs[SHOWN - 1].1;
        let writer = thread::spawn(move || {
            tx.upsert(last, 2).expect("open");
            tx
        });
        feed.drain(Budget::until(std::time::Instant::now()), |slot, row| {
            shown[slot as usize] = *row;
        });
        let _tx = writer.join().expect("writer");
        let mut newest = [1; SHOWN];
        newest[SHOWN - 1] = 2;
        assert!(
            shown == newest || changes.take(|_| {}),
            "the slots show {shown:?} with no wake to follow"
        );
        let mut lasts = 0;
        feed.drain(Budget::UNLIMITED, |slot, row| {
            shown[slot as usize] = *row;
            lasts += usize::from(slot as usize == SHOWN - 1);
        });
        assert_eq!(shown, newest);
        assert!(lasts <= 1, "the 17th slot applied {lasts} times");
    });
}

/// A row (its value, and whether a write of it yields) whose `==` yields
/// to the scheduler when both rows say so. A write to a shown key compares
/// its row with itself between its copy and its swap (a hook in the loom
/// build's publish), so loom runs another thread while that write is
/// paused inside its copy. The writer's compare with the old row, under
/// the table's lock, does not yield (only the new row says so), which
/// keeps the model small. Rows compare by value.
#[derive(Clone, Copy, Debug)]
struct Yielding(u32, bool);

impl PartialEq for Yielding {
    fn eq(&self, other: &Self) -> bool {
        if self.1 && other.1 {
            thread::yield_now();
        }
        self.0 == other.0
    }
}

/// A drain beside a writer, with no lock between them. A writer writes a
/// shown row twice (the second pauses inside its copy) while the UI thread
/// drains twice, each time the table is reported. Once the writer is done,
/// the slot shows the last row or the table's bit is set (no wake lost),
/// and a last drain ends on the last row. Positive controls: some
/// interleaving's drain applies the first row between the two writes, and
/// some drain takes the slot's bit with no fresh row (an earlier drain took
/// the row the bit was set for, and a newer one), counted where the drain
/// finds it.
#[test]
fn a_drain_beside_a_writer_never_loses_the_newest_row() {
    let between = std::sync::Arc::new(AtomicUsize::new(0));
    let stale_bits = std::sync::Arc::new(AtomicUsize::new(0));
    let (between_seen, stale_seen) = (
        std::sync::Arc::clone(&between),
        std::sync::Arc::clone(&stale_bits),
    );
    model_counted("row table drain beside a writer", move || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<Yielding>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(Yielding(0, false)).expect("room");
        let mut shown = u32::MAX;
        slots
            .assign(&[(0, key)], |_, row| shown = row.0)
            .expect("known");
        let writer = thread::spawn(move || {
            tx.upsert(key, Yielding(1, false)).expect("open");
            tx.upsert(key, Yielding(2, true)).expect("open");
            tx
        });
        for _ in 0..2 {
            if changes.take(|_| {}) {
                let drained = feed.drain(Budget::UNLIMITED, |_, row| shown = row.0);
                if drained.applied == 1 && shown == 1 {
                    between_seen.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let _tx = writer.join().expect("writer");
        assert!(
            shown == 2 || changes.take(|_| {}),
            "the slot shows {shown} with no wake to follow"
        );
        feed.drain(Budget::UNLIMITED, |_, row| shown = row.0);
        assert_eq!(shown, 2);
        stale_seen.fetch_add(feed.stale_bits(), Ordering::Relaxed);
    });
    assert!(
        between.load(Ordering::Relaxed) > 0,
        "no interleaving drained between the writes"
    );
    assert!(
        stale_bits.load(Ordering::Relaxed) > 0,
        "no interleaving found a bit with no fresh row"
    );
}

/// A drain beside writes to two shown slots: a writer writes the first
/// slot's row, the second's, then the first's again, while the UI thread
/// drains twice, each time the table is reported. Once the writer is done,
/// both slots show their last rows or the table's bit is set (no wake
/// lost), and a last drain ends on them. The losses one slot written twice
/// cannot show: a write whose bit lands after a drain took the words, to a
/// slot that drain did not take, sends a mark only if the drain cleared
/// the flag first; and a write after a drain that found nothing sees that
/// drain's cleared flag only through the drain's swap of its word.
/// Positive controls: some drain applies the first slot's row alone, and
/// some drain finds nothing (its mark's bit was taken by the drain
/// before).
#[test]
fn a_drain_beside_writes_to_two_slots_loses_no_wake() {
    let first_alone = std::sync::Arc::new(AtomicUsize::new(0));
    let nothing = std::sync::Arc::new(AtomicUsize::new(0));
    let (alone_seen, nothing_seen) = (
        std::sync::Arc::clone(&first_alone),
        std::sync::Arc::clone(&nothing),
    );
    model_counted("row table drain beside writes to two slots", move || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<Yielding>::new(&changes, Capacity::new(2, 2), 2);
        let first = tx.insert(Yielding(0, false)).expect("room");
        let second = tx.insert(Yielding(0, false)).expect("room");
        let mut shown = [u32::MAX; 2];
        slots
            .assign(&[(0, first), (1, second)], |slot, row| {
                shown[slot as usize] = row.0;
            })
            .expect("known");
        let writer = thread::spawn(move || {
            tx.upsert(first, Yielding(1, false)).expect("open");
            tx.upsert(second, Yielding(1, false)).expect("open");
            tx.upsert(first, Yielding(2, false)).expect("open");
            tx
        });
        for _ in 0..2 {
            if changes.take(|_| {}) {
                let stale = feed.stale_bits();
                let drained =
                    feed.drain(Budget::UNLIMITED, |slot, row| shown[slot as usize] = row.0);
                if shown == [1, 0] {
                    alone_seen.fetch_add(1, Ordering::Relaxed);
                }
                if drained.applied == 0 && feed.stale_bits() == stale {
                    nothing_seen.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let _tx = writer.join().expect("writer");
        assert!(
            shown == [2, 1] || changes.take(|_| {}),
            "the slots show {shown:?} with no wake to follow"
        );
        feed.drain(Budget::UNLIMITED, |slot, row| shown[slot as usize] = row.0);
        assert_eq!(shown, [2, 1]);
    });
    assert!(
        first_alone.load(Ordering::Relaxed) > 0,
        "no drain applied the first slot's row alone"
    );
    assert!(
        nothing.load(Ordering::Relaxed) > 0,
        "no drain found nothing"
    );
}

/// The shown slots' cells alone: one thread publishes four rows to a slot
/// while another takes it three times, so a cell the drain read comes
/// back to the writer and is written again (it takes four publishes and
/// two takes). loom reports a write that overlaps a read with no
/// happens-before edge, which is what the swaps' orderings give; the rows
/// the drain takes only grow, and it ends on the last. No preemption bound:
/// a cell the drain read comes back to the writer only after several
/// switches.
#[test]
fn the_shown_cells_pass_between_writer_and_drain_with_one_owner() {
    model_bounded("row table shown cells", None, 1_000, || {
        let (mut writer, mut reader) = cells::row_table::shown_ends(1);
        let publisher = thread::spawn(move || {
            for row in 1..=4 {
                writer.publish(0, row);
            }
        });
        let mut last = 0;
        for _ in 0..3 {
            if let Some(row) = reader.take(0) {
                assert!(row > last, "took {row} after {last}");
                last = row;
            }
        }
        publisher.join().expect("publisher");
        if let Some(row) = reader.take(0) {
            last = row;
        }
        assert_eq!(last, 4);
    });
}

/// An assign that moves a slot from one key to another while a writer
/// writes both. The UI thread shows key A in slot 0, drains if reported,
/// moves the slot to key B, and drains again if reported. No drain after
/// the move applies a row of A's (the move publishes B's row as the
/// slot's newest, so a row of A's still pending is never read), and the
/// slot ends on B's last row.
#[test]
fn an_assign_then_a_write_then_a_drain_never_shows_the_old_key() {
    model_counted("row table move beside writes", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(2, 2), 1);
        let a = tx.insert(10).expect("room");
        let b = tx.insert(20).expect("room");
        let mut shown = u32::MAX;
        slots
            .assign(&[(0, a)], |_, row| shown = *row)
            .expect("known");
        let writer = thread::spawn(move || {
            tx.upsert(a, 11).expect("open");
            tx.upsert(b, 21).expect("open");
            tx
        });
        if changes.take(|_| {}) {
            feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        }
        slots
            .assign(&[(0, b)], |_, row| shown = *row)
            .expect("known");
        assert!(shown >= 20, "the move applied {shown}");
        if changes.take(|_| {}) {
            feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
            assert!(shown >= 20, "a drain after the move applied {shown}");
        }
        let _tx = writer.join().expect("writer");
        assert!(
            shown == 21 || changes.take(|_| {}),
            "the slot shows {shown} with no wake to follow"
        );
        feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        assert!(shown >= 20, "a last drain applied {shown}");
        assert_eq!(shown, 21);
    });
}

/// A drain with a spent budget between two writes. A writer writes a
/// shown row twice more while the UI thread drains in full once, then
/// with no budget, each after taking the table's bit: a spent drain still
/// clears the first-mark flag a write may have set during the full drain
/// (or carries the slot and marks the table), so the last write is never
/// left with the flag set and no mark to come.
#[test]
fn a_spent_drain_between_writes_keeps_the_last_wake() {
    model_counted("row table spent drain", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let key = tx.insert(0).expect("room");
        let mut shown = u32::MAX;
        slots
            .assign(&[(0, key)], |_, row| shown = *row)
            .expect("known");
        tx.upsert(key, 1).expect("open");
        let writer = thread::spawn(move || {
            tx.upsert(key, 2).expect("open");
            tx.upsert(key, 3).expect("open");
            tx
        });
        changes.take(|_| {});
        feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        changes.take(|_| {});
        feed.drain(Budget::events(0), |_, row| shown = *row);
        let _tx = writer.join().expect("writer");
        assert!(
            shown == 3 || changes.take(|_| {}),
            "the slot shows {shown} with no wake to follow"
        );
        feed.drain(Budget::UNLIMITED, |_, row| shown = *row);
        assert_eq!(shown, 3);
    });
}

/// An insert between two pages of an extend. A writer extends a table by
/// two pages ([`BULK`] rows) while another inserts one row, and the table
/// has room for [`BULK`] keys: the extend reserves its room under its first
/// lock, so exactly one of the two gets the room, whole, and the extend
/// never finds its second page short.
#[test]
fn an_insert_between_two_pages_cannot_take_the_extends_room() {
    model_counted("row table extend room", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed: _feed,
            worker: _worker,
            ..
        } = RowTable::<u32>::new(&changes, Capacity::new(BULK as u32, BULK as u32), 1);
        let loader = {
            let tx = tx.clone();
            thread::spawn(move || {
                let rows = vec![1; BULK];
                let mut keys = Vec::new();
                let result = tx.extend(&rows, &mut keys);
                (result, keys.len())
            })
        };
        let inserted = tx.insert(9);
        let (extended, added) = loader.join().expect("loader");
        match (inserted, extended) {
            (Ok(_), Err(RowError::Full)) => assert_eq!(added, 0, "a refused extend adds nothing"),
            (Err(RowError::Full), Ok(())) => assert_eq!(added, BULK),
            other => panic!("the room went to both or neither: {other:?}"),
        }
    });
}

/// A write wakes the waiting worker. The worker waits once while a writer
/// writes two keys, a burst (the first write takes the worker's waiting
/// flag, so the second notifies nothing), with no nudge or close to wake
/// it: a lost wake leaves every thread blocked, which loom fails.
#[test]
fn a_write_wakes_the_waiting_worker() {
    model_counted("row table worker wake", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed,
            slots: _slots,
            mut worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(2, 2), 1);
        let a = tx.insert(0).expect("room");
        let b = tx.insert(0).expect("room");
        worker.take(|_, _| {});
        let waiter = thread::spawn(move || {
            assert!(worker.wait(), "open");
            worker
        });
        tx.upsert(a, 1).expect("open");
        tx.upsert(b, 1).expect("open");
        let _worker = waiter.join().expect("worker");
        drop(feed);
    });
}

/// A nudge alone wakes the waiting worker. The worker waits once while the
/// UI thread nudges, with no write and no close before the wait returns: a
/// nudge that sends no wake, or that takes the worker's waiting flag and
/// sends none (so the close after it finds the flag taken), leaves every
/// thread blocked, which loom fails.
#[test]
fn a_nudge_wakes_the_waiting_worker() {
    model_counted("row table nudge wake", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed,
            slots: _slots,
            mut worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(1, 1), 1);
        let waiter = thread::spawn(move || {
            assert!(worker.wait(), "open");
            worker
        });
        tx.nudge();
        let _worker = waiter.join().expect("worker");
        drop(feed);
    });
}

/// An extend the close meets. The UI thread drops the table's drain while
/// a writer extends the table by two pages ([`BULK`] rows): the extend adds
/// both pages, none (closed before it began), or its first rows alone and
/// returns `Closed`: the first page, or whole parts of [`LOOK`] rows of it (the
/// drop counts in, so the page in hand lets the lock go early). Whatever
/// it added is live with its keys in `keys`, and no other key is.
#[test]
fn an_extend_the_close_meets_keeps_the_pages_it_added() {
    // Positive controls: some interleaving closes between two parts, and
    // some inside the first page (the page in hand let the lock go early
    // for the drop: fewer than a page's keys), not only between pages.
    let between = std::sync::Arc::new(AtomicUsize::new(0));
    let inside = std::sync::Arc::new(AtomicUsize::new(0));
    let (counter, early) = (
        std::sync::Arc::clone(&between),
        std::sync::Arc::clone(&inside),
    );
    model_counted("row table extend close", move || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed,
            slots: _slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(BULK as u32, BULK as u32), 1);
        let loader = thread::spawn(move || {
            let mut keys = Vec::new();
            let result = tx.extend(&[7; BULK], &mut keys);
            (result, keys, tx)
        });
        drop(feed);
        let (result, keys, tx) = loader.join().expect("loader");
        match result {
            Ok(()) => assert_eq!(keys.len(), BULK),
            Err(RowError::Closed) if !keys.is_empty() => {
                assert!(
                    keys.len().is_multiple_of(LOOK) && keys.len() <= PAGE,
                    "{} keys",
                    keys.len()
                );
                counter.fetch_add(1, Ordering::Relaxed);
                if keys.len() < PAGE {
                    early.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(RowError::Closed) => {}
            Err(other) => panic!("{other:?}"),
        }
        // Keys are dense from 0 in a new table: the keys handed back are the
        // first ones, live, and the next one is not handed out. (A read a
        // key would cost loom a branch each, past its bound.)
        let n = keys.len() as u32;
        assert!(keys.iter().copied().eq(0..n), "keys {keys:?}");
        assert!(n == 0 || tx.get(n - 1) == Some(7), "the last key is live");
        assert!(
            n as usize == BULK || tx.get(n).is_none(),
            "no key past them"
        );
    });
    assert!(
        between.load(Ordering::Relaxed) > 0,
        "no interleaving closed between the pages"
    );
    assert!(
        inside.load(Ordering::Relaxed) > 0,
        "no interleaving closed inside the first page (a part's early exit)"
    );
}

/// Two extends at once, each of two pages ([`BULK`] rows). With room for
/// both extends, both get their room, whole, with distinct keys holding their
/// writer's rows; with room for one key fewer, exactly one does, the other
/// adds nothing, and the last [`PAGE`] keys are still there to extend by.
/// So the
/// room counts both reservations, once each, and gives them back (none is
/// left reserved), and no chunk is allocated under the lock. Returns
/// whether a writer's keys were not one dense range (the two extends'
/// pages interleaved).
fn two_extends_at_once(max: u32) -> bool {
    let (changes, _) = counted_changes();
    let RowTable {
        tx,
        feed: _feed,
        slots: _slots,
        worker: _worker,
    } = RowTable::<u32>::new(&changes, Capacity::new(max, 0), 1);
    let loaders: Vec<_> = (1..=2)
        .map(|row| {
            let tx = tx.clone();
            thread::spawn(move || {
                let mut keys = Vec::new();
                let result = tx.extend(&[row; BULK], &mut keys);
                (row, result, keys)
            })
        })
        .collect();
    let mut seen = vec![0_u32; max as usize];
    let mut added = 0;
    let mut interleaved = false;
    for loader in loaders {
        let (row, result, keys) = loader.join().expect("loader");
        interleaved |= keys.windows(2).any(|pair| pair[1] != pair[0] + 1);
        match result {
            Ok(()) => assert_eq!(keys.len(), BULK),
            Err(RowError::Full) => assert!(keys.is_empty(), "a refused extend adds nothing"),
            Err(other) => panic!("{other:?}"),
        }
        // A first and last read of each writer's keys (a read a key
        // would cost loom a branch each, past its bound).
        if let (Some(&first), Some(&last)) = (keys.first(), keys.last()) {
            assert_eq!((tx.get(first), tx.get(last)), (Some(row), Some(row)));
        }
        for key in keys {
            assert_eq!(seen[key as usize], 0, "key {key} handed out twice");
            seen[key as usize] = row;
            added += 1;
        }
    }
    let both = 2 * BULK as u32;
    let expected = if max >= both { 2 * BULK } else { BULK };
    assert_eq!(added, expected, "room for {max}");
    assert_eq!(tx.reserved(), 0, "the room given back");
    assert_eq!(tx.grown_under_lock(), 0, "a chunk allocated under the lock");
    if max < both {
        let mut rest = Vec::new();
        tx.extend(&[9; PAGE], &mut rest)
            .expect("the room given back");
    }
    interleaved
}

#[test]
fn two_extends_at_once_share_the_room_whole() {
    // Positive control: some interleaving interleaves the two extends'
    // pages.
    let interleaved = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&interleaved);
    model_counted("row table two extends, room for both", move || {
        if two_extends_at_once(2 * BULK as u32) {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    });
    assert!(
        interleaved.load(Ordering::Relaxed) > 0,
        "no interleaving interleaved the pages"
    );
    model_counted("row table two extends, room for one", || {
        two_extends_at_once(2 * BULK as u32 - 1);
    });
}

/// An extend whose chunks another extend's growth used. A table holds a
/// chunk's keys but one, so one key is left in its first chunk, and a
/// spare is made. One writer extends by [`BULK`] rows (its keys need the
/// spare alone), while
/// another extends by one: if that one's key is the last of the first
/// chunk, the long extend's second page grows into a chunk it did not
/// make. Its page tops the chunk up outside the lock, so no interleaving
/// allocates a chunk under the lock.
#[test]
fn an_extend_whose_chunks_another_used_grows_none_under_the_lock() {
    // Positive control: some interleaving has the short extend take the
    // first chunk's last key.
    let first = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&first);
    model_counted("row table extend top-up", move || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed: _feed,
            slots: _slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(4 * CHUNK, CHUNK), 1);
        let mut keys = Vec::new();
        tx.extend(&[0; CHUNK_KEYS - 1], &mut keys).expect("room");
        let long = {
            let tx = tx.clone();
            thread::spawn(move || {
                let mut keys = Vec::new();
                tx.extend(&[1; BULK], &mut keys).expect("room");
            })
        };
        let short = {
            let tx = tx.clone();
            thread::spawn(move || {
                let mut keys = Vec::new();
                tx.extend(&[2], &mut keys).expect("room");
                keys[0]
            })
        };
        long.join().expect("long");
        if short.join().expect("short") == CHUNK - 1 {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        assert_eq!(tx.grown_under_lock(), 0, "a chunk allocated under the lock");
    });
    assert!(
        first.load(Ordering::Relaxed) > 0,
        "the short extend never took the first chunk's last key"
    );
}

/// The close meets an extend's top-up. The table holds a chunk's keys but
/// one and a spare; a writer extends by [`BULK`] rows while the UI thread
/// extends by one (taking the first chunk's last key first in some orders,
/// so the long extend's
/// second page tops up outside the lock) and then drops the feed. The
/// page's look after its top-up sees the close: no row is handed out
/// after it.
#[test]
fn the_close_meeting_a_top_up_stops_the_extend() {
    // Positive control: some interleaving closes between the pages after
    // the short extend took the first chunk's last key (the top-up window
    // itself is shown
    // by a copy that checks the close only before the top-up, which this
    // model fails).
    let topped = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&topped);
    model_counted("row table close meets top-up", move || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed,
            slots: _slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(4 * CHUNK, CHUNK), 1);
        let mut keys = Vec::new();
        tx.extend(&[0; CHUNK_KEYS - 1], &mut keys).expect("room");
        let long = {
            let tx = tx.clone();
            thread::spawn(move || {
                let mut keys = Vec::new();
                let result = tx.extend(&[1; BULK], &mut keys);
                (result, keys.len())
            })
        };
        let mut short = Vec::new();
        let _ = tx.extend(&[2], &mut short);
        drop(feed);
        let (result, added) = long.join().expect("long");
        if result == Err(RowError::Closed) && added == PAGE && short.first() == Some(&(CHUNK - 1)) {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        assert_eq!(
            tx.handed_closed(),
            0,
            "rows handed out after the close ({result:?}, {added})"
        );
        assert_eq!(tx.reserved(), 0, "the room given back");
    });
    assert!(
        topped.load(Ordering::Relaxed) > 0,
        "no interleaving closed between the pages after the short extend took the first \
         chunk's last key"
    );
}

/// The UI thread's flagged lock beside a writer between pages. A writer
/// extends a table by two pages ([`BULK`] rows) while the UI thread assigns a
/// slot: the writer stands aside while the UI thread waits for the lock,
/// and the UI thread lowers its flag once it has it, so both finish (loom
/// fails a model that spins for good) and the slot shows its row.
#[test]
fn an_assign_beside_a_paging_writer_finishes_and_shows_its_row() {
    model_counted("row table stand aside", || {
        let (changes, _) = counted_changes();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            worker: _worker,
        } = RowTable::<u32>::new(&changes, Capacity::new(BULK as u32 + 1, BULK as u32 + 1), 1);
        let key = tx.insert(5).expect("room");
        let loader = thread::spawn(move || {
            let mut keys = Vec::new();
            tx.extend(&[1; BULK], &mut keys).expect("room");
            keys.len()
        });
        let mut shown = u32::MAX;
        slots
            .assign(&[(0, key)], |_, row| shown = *row)
            .expect("known");
        assert_eq!(loader.join().expect("loader"), BULK);
        assert_eq!(shown, 5);
    });
}
