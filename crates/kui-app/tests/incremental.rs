//! The incremental oracle: incremental equals fresh, and five planted
//! bugs and the alternating control are caught by the checks they break.

use kui_app::testing::incremental::{self, Check, Failure, Run};
use kui_core::node::Mutant;
use kui_core::phase::EdgeMutant;

#[test]
fn incremental_equals_fresh_over_the_suite() {
    let run = Run::SUITE.from_env();
    let summary = incremental::check(&run).unwrap_or_else(|failure| panic!("{failure}"));
    println!("{summary:?}");
    assert_eq!(summary.ops, run.ops);
    for kind in [
        "mount",
        "unmount",
        "move",
        "flags",
        "reserve",
        "rows",
        "store",
        "set",
        "push",
        "reads",
        "phase write",
    ] {
        assert!(
            summary.by_kind.get(kind).is_some_and(|n| *n > 0),
            "no {kind}: {summary:?}"
        );
    }
}

#[test]
#[ignore = "10^5 ops; run: cargo test -p kui-app --release --test incremental -- --ignored"]
fn incremental_equals_fresh_over_a_long_run() {
    let run = Run::LONG.from_env();
    let summary = incremental::check(&run).unwrap_or_else(|failure| panic!("{failure}"));
    println!("{summary:?}");
    assert_eq!(summary.ops, run.ops);
}

/// A run with `mutant` planted on the live table: it must fail.
fn hunt(mutant: Mutant) -> Failure {
    let failure = incremental::check_with(&Run::HUNT, |phases| phases.plant_table(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    failure
}

/// A run with `mutant` planted on the live edges, `ignore` not checked:
/// it must fail.
fn hunt_edges(mutant: EdgeMutant, ignore: &'static [Check]) -> Failure {
    let run = Run {
        ignore,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| phases.plant_edges(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    failure
}

#[test]
fn an_unmount_that_leaves_a_child_mounted_is_caught() {
    let failure = hunt(Mutant::UnmountLeavesChild);
    for check in [
        Check::Structure,
        Check::UnmountReport,
        Check::Reachable,
        Check::Totals,
        Check::Fresh,
    ] {
        assert!(failure.failed(check), "{check:?}: {failure}");
    }
}

#[test]
fn a_slot_that_keeps_its_generation_is_caught() {
    let failure = hunt(Mutant::GenerationStays);
    assert!(failure.failed(Check::StaleIds), "{failure}");
}

#[test]
fn a_row_block_that_keeps_its_generation_is_caught() {
    let failure = hunt(Mutant::RowGenerationStays);
    assert!(failure.failed(Check::StaleRows), "{failure}");
}

#[test]
fn a_dropped_reverse_edge_is_caught() {
    let failure = hunt_edges(EdgeMutant::DropEdge, &[]);
    assert!(failure.failed(Check::Edges), "{failure}");
}

/// Without the edge check, the reader a dropped edge no longer reaches
/// is missed by the next change.
#[test]
fn a_dropped_reverse_edge_is_caught_by_the_lanes_that_run() {
    let failure = hunt_edges(EdgeMutant::DropEdge, &[Check::Edges]);
    assert!(failure.failed(Check::Lanes), "{failure}");
}

#[test]
fn a_stale_back_pointer_is_caught() {
    let failure = hunt_edges(EdgeMutant::StaleBack, &[]);
    assert!(failure.failed(Check::Edges), "{failure}");
}

/// The control: leaves that read their list rotated every other run
/// rewrite edges in batches that changed no read list.
#[test]
fn an_alternating_read_order_is_caught() {
    let run = Run {
        ignore: &[Check::Edges, Check::Fresh],
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, incremental::plant_alternating)
        .expect_err("the alternating reads went unseen");
    println!("alternating: {failure}");
    assert!(failure.failed(Check::EdgeWrites), "{failure}");
}
