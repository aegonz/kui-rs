//! The incremental oracle: incremental equals fresh, and three planted
//! bugs are caught by the checks they break.

use kui_app::testing::incremental::{self, Check, Failure, Run};
use kui_core::node::Mutant;

#[test]
fn incremental_equals_fresh_over_the_suite() {
    let run = Run::SUITE.from_env();
    let summary = incremental::check(&run).unwrap_or_else(|failure| panic!("{failure}"));
    println!("{summary:?}");
    assert_eq!(summary.ops, run.ops);
    for kind in ["mount", "unmount", "move", "flags", "reserve", "rows"] {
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
    let failure = incremental::check_with(&Run::HUNT, |nodes| nodes.plant(mutant))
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
