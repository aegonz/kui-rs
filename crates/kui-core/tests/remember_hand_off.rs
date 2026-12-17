//! A session copies a window's remembered changes out of the hand-off
//! under the hand-off's lock (the lock the UI thread takes at the end of a
//! step that changed a value), and applies them to its file after letting
//! it go: the copy allocates nothing, whether every value changed or one
//! did, and the batch then gives the same changes the hand-off's own drain
//! gives. A key the window's table evicts at its cap reaches the hand-off
//! with no allocation under the lock either, and so does a value restored
//! from the file, whose key the view's claim replaces with its own.

use std::borrow::Cow;

use kui_core::phase::{Config, Phases, RememberBatch, RememberChange, RememberHandOff};
use kui_counters::alloc::{Counting, Snapshot};
use kui_types::{RememberKey, Remembered, Slot};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const COLS: RememberKey = RememberKey::new("ledger.cols");

/// One change as a batch or a drain gives it: key, sub, value, and
/// whether it is a drop.
type Change = (String, u16, Option<Remembered>, bool);

fn owned(change: RememberChange<'_>) -> Change {
    match change {
        RememberChange::Drop { key, sub } => (key.to_owned(), sub, None, true),
        RememberChange::Set { key, sub, value } => (key.to_owned(), sub, value, false),
    }
}

/// `hand_off.drain_into(batch)`, and the allocations it made on this
/// thread.
fn copy(hand_off: &mut RememberHandOff, batch: &mut RememberBatch) -> u64 {
    let start = Snapshot::now();
    hand_off.drain_into(batch);
    Snapshot::now().since(start).allocs()
}

fn applied(batch: &mut RememberBatch) -> Vec<Change> {
    let mut got = Vec::new();
    batch.apply(|change| got.push(owned(change)));
    assert!(batch.is_empty(), "the batch kept a change it gave");
    got
}

#[test]
fn the_copy_under_the_hand_offs_lock_allocates_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut hand_off = RememberHandOff::default();
    let mut batch = RememberBatch::default();
    let slots: Vec<Slot> = (0..32)
        .map(|sub| phases.lease().remember_slot(COLS, sub))
        .collect();

    // Every value changed: the first hand-over of a run.
    for (i, &slot) in slots.iter().enumerate() {
        phases.lease().remember(slot, Remembered::Num(i as f64));
    }
    assert!(phases.take_remembered(&mut hand_off));
    assert_eq!(
        copy(&mut hand_off, &mut batch),
        0,
        "the first copy allocated"
    );
    assert!(
        hand_off.is_empty(),
        "the copy left a change in the hand-off"
    );
    let first = applied(&mut batch);
    let want: Vec<Change> = (0..32u16)
        .map(|sub| {
            (
                "ledger.cols".to_owned(),
                sub,
                Some(Remembered::Num(f64::from(sub))),
                false,
            )
        })
        .collect();
    assert_eq!(first, want);

    // One value changed: the steady state (a scroll spot).
    for round in 0..3 {
        phases
            .lease()
            .remember(slots[17], Remembered::Num(100.0 + f64::from(round)));
        assert!(phases.take_remembered(&mut hand_off));
        assert_eq!(
            copy(&mut hand_off, &mut batch),
            0,
            "a steady copy allocated"
        );
        assert_eq!(
            applied(&mut batch),
            [(
                "ledger.cols".to_owned(),
                17,
                Some(Remembered::Num(100.0 + f64::from(round))),
                false,
            )]
        );
    }

    // Two values changed: the batch gives them in slot order, as the
    // hand-off's own drain would.
    phases.lease().remember(slots[30], Remembered::Num(8.0));
    phases.lease().remember(slots[3], Remembered::Num(7.0));
    assert!(phases.take_remembered(&mut hand_off));
    assert_eq!(
        copy(&mut hand_off, &mut batch),
        0,
        "a copy of two allocated"
    );
    assert_eq!(
        applied(&mut batch),
        [
            (
                "ledger.cols".to_owned(),
                3,
                Some(Remembered::Num(7.0)),
                false
            ),
            (
                "ledger.cols".to_owned(),
                30,
                Some(Remembered::Num(8.0)),
                false
            ),
        ]
    );
}

/// At the cap, a claim takes the place of the stalest value not claimed
/// this run; the take that hands its key's drop to the session swaps the
/// buffers instead of copying into the hand-off's (which has no room).
#[test]
fn an_evicted_key_reaches_the_hand_off_with_no_allocation() {
    let names: Vec<&'static str> = (0..256)
        .map(|at| &*Box::leak(format!("view.{at}").into_boxed_str()))
        .collect();
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut hand_off = RememberHandOff::default();
    let mut batch = RememberBatch::default();
    phases.lease().restore_remembered(
        names
            .iter()
            .enumerate()
            .map(|(at, &name)| (Cow::Borrowed(name), 0, Remembered::Int(1), at as u32 + 1)),
    );
    let tab = phases
        .lease()
        .remember_slot(RememberKey::new("ledger.tab"), 0);
    phases.lease().remember(tab, Remembered::Int(3));
    let start = Snapshot::now();
    let taken = phases.take_remembered(&mut hand_off);
    let allocs = Snapshot::now().since(start).allocs();
    assert!(taken);
    assert_eq!(allocs, 0, "the take under the lock allocated");
    assert_eq!(copy(&mut hand_off, &mut batch), 0, "the copy allocated");
    assert_eq!(
        applied(&mut batch),
        [
            ("view.0".to_owned(), 0, None, true),
            ("ledger.tab".to_owned(), 0, Some(Remembered::Int(3)), false),
        ]
    );
}

/// A value read from the file comes with a key of its own (a `String`);
/// the view's claim gives it the view's static key, so neither the take
/// under the lock on the UI thread nor the session's copy allocates for it.
#[test]
fn a_restored_keys_hand_over_allocates_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut hand_off = RememberHandOff::default();
    let mut batch = RememberBatch::default();
    phases.lease().restore_remembered([
        (
            Cow::Owned("ledger.cols".to_owned()),
            2,
            Remembered::Int(88),
            4,
        ),
        (
            Cow::Owned("ledger.split".to_owned()),
            0,
            Remembered::Num(0.28),
            3,
        ),
    ]);
    let cols = phases.lease().remember_slot(COLS, 2);
    let split = phases
        .lease()
        .remember_slot(RememberKey::new("ledger.split"), 0);
    assert_eq!(phases.lease().restored(cols), Some(Remembered::Int(88)));
    phases.lease().remember(split, Remembered::Num(0.5));
    let start = Snapshot::now();
    let taken = phases.take_remembered(&mut hand_off);
    let allocs = Snapshot::now().since(start).allocs();
    assert!(taken);
    assert_eq!(allocs, 0, "the take of restored keys allocated");
    assert_eq!(copy(&mut hand_off, &mut batch), 0, "the copy allocated");
    assert_eq!(
        applied(&mut batch),
        [
            (
                "ledger.cols".to_owned(),
                2,
                Some(Remembered::Int(88)),
                false
            ),
            (
                "ledger.split".to_owned(),
                0,
                Some(Remembered::Num(0.5)),
                false
            ),
        ]
    );
}
