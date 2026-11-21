//! The keyed reconcile's bars at 100,000 siblings (`s5-design.md` §2),
//! counted by `kui-counters`' allocator for this thread:
//! - (a) one child changed through its own source: 1 visit, 0 compares;
//! - (b) an equal rebind: nothing visited below the child;
//! - (c) a parent re-run with every child equal: 1 visit, 100,000
//!   compares, 100,000 skips, 0 allocations;
//! - (d) one child unequal: 2 visits (the parent's Build, the child's
//!   Paint), 100,000 compares, 0 allocations;
//! - (e) one child moved: the scratch index built once and 0 allocations,
//!   on a reconcile that follows a larger one; the time is printed.
//!
//! The controls: a planted allocation is counted, and the first index
//! build, which has no capacity yet, allocates.

use std::time::Instant;

use kui_core::ab::ReconcileLoad;
use kui_core::phase::{BUILD, PAINT};
use kui_counters::alloc::{Counting, Snapshot};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const SIBLINGS: usize = 100_000;

/// Allocations `f` makes on this thread, and its result.
fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn own_source_and_equal_rebinds_cost_what_the_bars_say() {
    let mut load = ReconcileLoad::new(SIBLINGS);
    // (a)
    load.set_own(7);
    let step = load.frame();
    assert_eq!(
        (step.total(), step.lane(PAINT), step.compares()),
        (1, 1, 0),
        "(a): key 0's Paint alone, nothing compared"
    );
    assert_eq!(load.seen(0), Some(7));
    // (b) and (c), warmed.
    for _ in 0..3 {
        load.tick();
        load.frame();
    }
    load.tick();
    let (allocs, step) = allocations(|| load.frame());
    assert_eq!(
        (step.total(), step.lane(BUILD)),
        (1, 1),
        "(b): the parent's Build, nothing below its children"
    );
    assert_eq!(
        (step.compares(), step.skips(), allocs),
        (SIBLINGS as u64, SIBLINGS as u64, 0),
        "(c)"
    );
    // (d), warmed.
    for key in 1..4 {
        load.bump(key);
        load.frame();
    }
    load.bump(SIBLINGS as u64 / 2);
    let (allocs, step) = allocations(|| load.frame());
    assert_eq!(
        (step.total(), step.lane(BUILD), step.lane(PAINT)),
        (2, 1, 1),
        "(d): the parent's Build and the child's Paint"
    );
    assert_eq!(
        (step.compares(), step.skips(), allocs),
        (SIBLINGS as u64, SIBLINGS as u64 - 1, 0),
        "(d)"
    );
    assert_eq!(
        load.seen(SIBLINGS as u64 / 2),
        Some(SIBLINGS as u64 / 2 + 1)
    );
}

#[test]
fn a_move_builds_the_index_once_and_allocates_nothing_warm() {
    let mut load = ReconcileLoad::new(SIBLINGS);
    // The control and the warm-up: the last child to the front indexes
    // every child, and the cold index allocates.
    let builds = load.index_builds();
    load.move_child(SIBLINGS - 1, 0);
    let (cold, _) = allocations(|| load.frame());
    assert!(cold > 0, "the cold index allocates");
    assert_eq!(load.index_builds(), builds + 1);
    // (e): a child from the middle to the second place indexes all but
    // the first, within the capacity the larger build left.
    let mut model: Vec<u64> = (0..SIBLINGS as u64).collect();
    model.rotate_right(1);
    let mut times = Vec::with_capacity(8);
    for round in 0..8 {
        let key = model.remove(SIBLINGS / 2 + round);
        model.insert(1, key);
        load.move_child(SIBLINGS / 2 + round, 1);
        let builds = load.index_builds();
        let start = Instant::now();
        let (allocs, _) = allocations(|| load.frame());
        times.push(start.elapsed());
        assert_eq!(load.index_builds(), builds + 1, "round {round}: one build");
        assert_eq!(allocs, 0, "round {round}");
    }
    assert!(load.keys() == model, "the children follow the order");
    times.sort();
    eprintln!(
        "(e) a move among {SIBLINGS} siblings: median {:?}, best {:?} ({} build)",
        times[times.len() / 2],
        times[0],
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
    );
}
