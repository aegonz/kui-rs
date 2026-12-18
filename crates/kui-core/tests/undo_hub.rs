//! The app undo hub's allocation floor (design 1.12 §9, test 15): once its
//! lists have grown to their working size, a push of a `Copy` edit, pushes
//! alternating three edit types, and Undo and Redo of single-edit groups
//! allocate nothing, past the group limit (each push drops the oldest
//! group). Counted by `kui-counters`' allocator for the measuring thread.
//!
//! Also: a push that drops a redo list past 256 KiB, and a clear of a
//! history past it, allocate and free nothing in the call; the edits are
//! freed at the hand-off.
//!
//! The positive control plants one allocation in a measured region and
//! sees it counted, so a zero is a reading, not a counter that never moves.

use kui_core::phase::{Config, Lease, Phases, StateId};
use kui_core::undo::{Outcome, UndoEdit};
use kui_counters::alloc::{Counting, Snapshot};
use kui_types::{Command, MenuText};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Pushes before the count: past the default 100 groups, so the lists
/// reach the size the limit holds them to.
const WARMUP: usize = 400;

/// Pushes counted.
const SAMPLE: usize = 1_000;

/// Allocations `f` makes on this thread.
fn allocations(f: impl FnOnce()) -> u64 {
    counts(f).allocs()
}

/// What `f` allocates and frees on this thread.
fn counts(f: impl FnOnce()) -> Snapshot {
    let before = Snapshot::now();
    f();
    Snapshot::now().since(before)
}

/// The app's data: one value per edit type.
#[derive(Default)]
struct Doc {
    values: [i32; 3],
}

/// A plain `Copy` edit of `values[N]`: three types, by `N`.
#[derive(Clone, Copy)]
struct Step<const N: usize> {
    doc: StateId<Doc>,
    from: i32,
    to: i32,
}

impl<const N: usize> Step<N> {
    fn write(self, cx: &mut Lease<'_>, value: i32) -> Outcome {
        cx.update(self.doc, |doc, _| doc.values[N] = value)
            .map_or(Outcome::Gone, |()| Outcome::Done)
    }
}

impl<const N: usize> UndoEdit for Step<N> {
    fn name(&self) -> MenuText {
        MenuText::from_static("Step")
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.write(cx, self.from)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.write(cx, self.to)
    }
}

/// Apply `values[N] = to` and push its edit.
fn change<const N: usize>(phases: &mut Phases, doc: StateId<Doc>, to: i32) {
    let mut lease = phases.lease();
    let from = lease
        .update(doc, |doc, _| std::mem::replace(&mut doc.values[N], to))
        .expect("the doc");
    lease.undo_push(Step::<N> { doc, from, to });
}

/// One push of the type `i` picks, of three.
fn mixed(phases: &mut Phases, doc: StateId<Doc>, i: usize) {
    let to = i32::try_from(i).unwrap_or(0);
    match i % 3 {
        0 => change::<0>(phases, doc, to),
        1 => change::<1>(phases, doc, to),
        _ => change::<2>(phases, doc, to),
    }
}

/// A window whose hub has grown to its working size: past the limit with
/// every type, and its redo lists to the limit by Undo.
fn warm() -> (Phases, StateId<Doc>) {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let doc = phases.lease().insert_state(|_| Doc::default());
    for i in 0..WARMUP {
        mixed(&mut phases, doc, i);
    }
    for _ in 0..WARMUP {
        change::<0>(&mut phases, doc, 1);
    }
    for i in 0..WARMUP {
        mixed(&mut phases, doc, i);
    }
    while phases.app_undo(Command::Undo) {}
    while phases.app_undo(Command::Redo) {}
    (phases, doc)
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (mut phases, doc) = warm();
    let planted = allocations(|| {
        change::<0>(&mut phases, doc, 1);
        drop(std::hint::black_box(Box::new(7_u64)));
    });
    assert_eq!(planted, 1);
}

/// What a text field reads around each edit and Undo
/// (`Lease::undo_mark`, design 2.1 §3.3): two words copied, with no
/// allocation, between pushes, undos and redos of a warm hub.
#[test]
fn undo_mark_allocates_nothing() {
    let (mut phases, doc) = warm();
    let mut sum = 0_u64;
    let allocs = allocations(|| {
        for i in 0..SAMPLE {
            let (epoch, newest) = phases.lease().undo_mark();
            sum = sum.wrapping_add(u64::from(epoch) ^ newest);
            if i % 10 == 0 {
                change::<0>(&mut phases, doc, i32::try_from(i).unwrap_or(0));
            }
        }
    });
    std::hint::black_box(sum);
    assert_eq!(allocs, 0, "a mark, and the pushes between them");
    let planted = allocations(|| {
        std::hint::black_box(phases.lease().undo_mark());
        drop(std::hint::black_box(Box::new(7_u64)));
    });
    assert_eq!(planted, 1, "the count sees a planted allocation");
}

/// Test 15.
#[test]
fn push_allocates_nothing() {
    let (mut phases, doc) = warm();
    let copy = allocations(|| {
        for i in 0..SAMPLE {
            change::<0>(&mut phases, doc, i32::try_from(i).unwrap_or(0));
        }
    });
    assert_eq!(copy, 0, "a Copy edit's push");

    let (mut phases, doc) = warm();
    let mixed_pushes = allocations(|| {
        for i in 0..SAMPLE {
            mixed(&mut phases, doc, i);
        }
    });
    assert_eq!(mixed_pushes, 0, "pushes alternating three types");
    assert!(!phases.lease().undo_state().can_redo);

    let cycles = allocations(|| {
        for _ in 0..SAMPLE / 10 {
            for _ in 0..10 {
                assert!(phases.app_undo(Command::Undo));
            }
            for _ in 0..10 {
                assert!(phases.app_undo(Command::Redo));
            }
        }
        // A push that drops a ten-group redo list.
        for _ in 0..10 {
            assert!(phases.app_undo(Command::Undo));
        }
        mixed(&mut phases, doc, 1);
    });
    assert_eq!(
        cycles, 0,
        "Undo and Redo, and a push that drops the redo list"
    );
}

/// An edit holding 64 KiB on the heap, which its drop frees.
struct Blob(Vec<u8>);

impl UndoEdit for Blob {
    fn name(&self) -> MenuText {
        MenuText::from_static("Blob")
    }

    fn undo(&mut self, _: &mut Lease<'_>) -> Outcome {
        Outcome::Done
    }

    fn redo(&mut self, _: &mut Lease<'_>) -> Outcome {
        Outcome::Done
    }

    fn heap_bytes(&self) -> usize {
        self.0.capacity()
    }
}

/// A push that drops a 640 KiB redo list, and a clear of a 640 KiB undo
/// list after it in the same iteration, allocate and free nothing in the
/// calls: each list is swapped out whole. The hand-off frees the edits.
#[test]
fn large_drops_free_nothing_in_the_handler() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let blob = || Blob(vec![0; 64 << 10]);
    for _ in 0..10 {
        phases.lease().undo_push(blob());
    }
    for _ in 0..10 {
        assert!(phases.app_undo(Command::Undo));
    }
    let mut next: Vec<Blob> = (0..10).map(|_| blob()).collect();
    let dropped = counts(|| {
        while let Some(edit) = next.pop() {
            phases.lease().undo_push(edit);
        }
        phases.lease().undo_clear();
    });
    assert_eq!(
        (dropped.allocs(), dropped.deallocs()),
        (0, 0),
        "the drops moved no edit and freed no buffer"
    );
    let state = phases.lease().undo_state();
    assert!(!state.can_undo && !state.can_redo);
    let freed = counts(|| phases.free_undo_drops());
    assert!(
        freed.deallocs() >= 20,
        "the twenty edits freed at the hand-off: {}",
        freed.deallocs()
    );
}
