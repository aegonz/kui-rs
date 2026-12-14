//! The data worker's workloads (`kui-render-bench ab`'s `data/`).
//!
//! - `data/resort_100k`: a sort change (the direction flips) at 100,000
//!   rows: a full radix sort, the order's rebuild and a box's fill. It is
//!   perfcheck's `data/resort_100k` row's step.
//! - `data/merge_ticks_300_100k`: 300 ticks on the sorted column at
//!   100,000 rows: a merge, the rebuild and a fill.
//! - `data/burst_3000_1m`: 3,000 ticks at 1,000,000 rows in one take: one
//!   merge, one publication.
//! - `data/totals_only_1m`: 300 ticks on a totaled column the sort does not
//!   use at 1,000,000 rows: new totals, no order copy.
//!
//! The frames are `kui_data::ab`'s, as the `table/` workloads' are
//! kui-table's (base's copy of this file is built against head's crates).
//! Each frame's writes to the row table are made before its interval opens:
//! the measured step is the worker's (take, work, fill), on this thread,
//! and every frame publishes.

use std::hint::black_box;

use kui_data::ab::Load;

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};

/// A sort change at 100,000 rows.
const RESORT: &str = "data/resort_100k";
/// 300 ticks merged at 100,000 rows.
const MERGE_TICKS: &str = "data/merge_ticks_300_100k";
/// A burst of 3,000 ticks at 1,000,000 rows.
const BURST: &str = "data/burst_3000_1m";
/// Ticks on a totaled column only, at 1,000,000 rows.
const TOTALS_ONLY: &str = "data/totals_only_1m";

/// The workloads, in report order: a slice, as [`super::cells::NAMES`]
/// explains.
pub const NAMES: &[&str] = &[RESORT, MERGE_TICKS, BURST, TOTALS_ONLY];

/// Warm-up and measured frames at 100,000 rows; a frame takes a few
/// milliseconds.
const FRAMES_100K: (u64, u64) = (16, 96);
/// The same at 1,000,000 rows, whose frames take tens of milliseconds.
const FRAMES_1M: (u64, u64) = (4, 24);

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`], or a frame that does not publish.
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    let (warmup, frames) = match name {
        RESORT | MERGE_TICKS => FRAMES_100K,
        BURST | TOTALS_ONLY => FRAMES_1M,
        _ => panic!("no data workload is named {name}"),
    };
    let mut load = Load::new(name).expect("a data workload");
    for _ in 0..warmup {
        load.prepare();
        assert!(black_box(load.step()), "{name}: a warm-up frame published");
    }
    let mut tally = Tally::default();
    for _ in 0..frames {
        load.prepare();
        let before = Mark::start();
        let published = black_box(load.step());
        let after = Mark::end();
        tally.add(before, after, 1, u64::from(published));
    }
    tally.into_run(name.to_owned(), advisory)
}
