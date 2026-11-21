//! The state model's workloads (`kui-render-bench ab`'s `core/`).
//!
//! - `core/cell_store`: per frame, a store and a read of each cell kind of
//!   `kui-core` (a `Local` edit, a `Latest` store and read, a `Shared`
//!   publication recycled in place and read), one inbox burst of 64 ticks
//!   pushed and drained whole, and the changed bits taken. Writer and
//!   reader run on this thread, so the counts are the cells' own work with
//!   no other thread's timing in them; the wake does nothing.
//! - `core/cell_store_equal`: per frame, a store of each value cell kind
//!   equal to its value (a `Local` set, a `Latest` store, a 64-word
//!   `Shared` store refilled in a recycled buffer and compared whole), the
//!   drain, which finds nothing, and a read of each cell: what an equal
//!   store costs, compare included.
//! - `core/rows_{1k,4k}_{none,1pct,all}`: a window's cell rows over 1,024
//!   or 4,096 cells, half `Latest` (one word) and half `Shared`, each with
//!   its row from a first read before the frames. Per frame, none, 1 % or
//!   all of the cells are stored, the drain (`Rows::take`) captures them,
//!   and each changed cell's readers read it twice from its row.
//!
//! The frames themselves are `kui_core::ab`'s: base's copy of this file is
//! built against head's `kui-core`, so it names none of the cells' API, and
//! a PR that changes the cells changes those bodies and is measured as a
//! product change.
//!
//! One measured interval covers every measured frame, as the host's
//! workloads do: a frame is a few thousand instructions, so the counters'
//! own system calls would be a large share of a per-frame interval.

use std::hint::black_box;

use kui_core::ab::{CellStore, CellStoreEqual, RowsLoad};

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};

/// Unmeasured frames before the measured ones.
const WARMUP: u64 = 600;
/// Measured frames.
const FRAMES: u64 = 2_400;

/// The cell-row workloads: name, cells, and cells of each kind stored a
/// frame.
const ROWS: [(&str, usize, usize); 6] = [
    ("core/rows_1k_none", 1_024, 0),
    ("core/rows_1k_1pct", 1_024, 5),
    ("core/rows_1k_all", 1_024, 512),
    ("core/rows_4k_none", 4_096, 0),
    ("core/rows_4k_1pct", 4_096, 20),
    ("core/rows_4k_all", 4_096, 2_048),
];

/// The workloads, in report order.
pub const NAMES: [&str; 8] = [
    "core/cell_store",
    "core/cell_store_equal",
    ROWS[0].0,
    ROWS[1].0,
    ROWS[2].0,
    ROWS[3].0,
    ROWS[4].0,
    ROWS[5].0,
];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    if name == NAMES[0] {
        return cell_store(name, advisory);
    }
    if name == NAMES[1] {
        return cell_store_equal(name, advisory);
    }
    let &(_, cells, stored) = ROWS
        .iter()
        .find(|workload| workload.0 == name)
        .unwrap_or_else(|| panic!("no core workload is named {name}"));
    rows(name, advisory, cells, stored)
}

fn cell_store(name: &str, advisory: bool) -> WorkloadRun {
    let mut load = CellStore::new();
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

fn cell_store_equal(name: &str, advisory: bool) -> WorkloadRun {
    let mut load = CellStoreEqual::new();
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// A `core/rows_*` workload: `cells` cells, `stored` of each kind stored
/// a frame.
fn rows(name: &str, advisory: bool, cells: usize, stored: usize) -> WorkloadRun {
    let mut load = RowsLoad::new(cells, stored);
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// Warm up, then count [`FRAMES`] frames over one interval.
fn measure(name: &str, advisory: bool, mut frame: impl FnMut(u64)) -> WorkloadRun {
    for k in 0..WARMUP {
        frame(k);
    }
    let before = Mark::start();
    for k in WARMUP..WARMUP + FRAMES {
        frame(k);
    }
    let after = Mark::end();
    let mut tally = Tally::default();
    tally.add(before, after, FRAMES, FRAMES);
    tally.into_run(name.to_owned(), advisory)
}
