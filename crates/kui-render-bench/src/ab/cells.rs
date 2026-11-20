//! The state model's workloads (`kui-render-bench ab`'s `core/`).
//!
//! - `core/cell_store`: per frame, a store and a read of each cell kind of
//!   `kui-core` (a `Local` edit, a `Latest` store and read, a `Shared`
//!   publication recycled in place and read), one inbox burst of 64 ticks
//!   pushed and drained whole, and the changed bits taken. Writer and
//!   reader run on this thread, so the counts are the cells' own work with
//!   no other thread's timing in them; the wake is a counter. It uses no
//!   frame-read API (the pin table, then the cell rows replacing it), so
//!   base's copy of it builds against head while that API changes.
//! - `core/rows_{1k,4k}_{none,1pct,all}`: a window's cell rows over 1,024
//!   or 4,096 cells, half `Latest` (one word) and half `Shared`, each with
//!   its row from a first read before the frames. Per frame, none, 1 % or
//!   all of the cells are stored, the drain ([`Rows::take`]) captures them,
//!   and each changed cell's readers read it twice from its row.
//!
//! One measured interval covers every measured frame, as the host's
//! workloads do: a frame is a few thousand instructions, so the counters'
//! own system calls would be a large share of a per-frame interval.

use std::hint::black_box;

use kui_core::cells::{Changes, Latest, Local, Rows, Shared};
use kui_core::inbox::{Budget, Inbox, Overflow};

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};

/// Unmeasured frames before the measured ones.
const WARMUP: u64 = 600;
/// Measured frames.
const FRAMES: u64 = 2_400;
/// Ticks pushed and drained per frame.
const BURST: u64 = 64;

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
pub const NAMES: [&str; 7] = [
    "core/cell_store",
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
    let &(_, cells, stored) = ROWS
        .iter()
        .find(|workload| workload.0 == name)
        .unwrap_or_else(|| panic!("no core workload is named {name}"));
    rows(name, advisory, cells, stored)
}

fn cell_store(name: &str, advisory: bool) -> WorkloadRun {
    let changes = Changes::new(64, || {});
    let mut local = Local::new([0_u64; 4]);
    let (latest, mut latest_tx) = Latest::new(&changes, (0.0_f64, 0_u64));
    let (shared, mut shared_tx) = Shared::new(&changes, vec![0_u64; 64]);
    let (mut inbox, inbox_tx) = Inbox::new(&changes, 256, Overflow::Block);
    let mut sum = 0_u64;
    let frame = |k: u64| {
        local.edit(|value| value[0] = k);
        sum = sum.wrapping_add(local.get()[0]);
        latest_tx.store((k as f64, k));
        sum = sum.wrapping_add(latest.get().1);
        shared_tx.store_with(|old| {
            let mut rows = old.unwrap_or_default();
            rows.clear();
            rows.resize(64, k);
            rows
        });
        sum = sum.wrapping_add(shared.get()[63]);
        for tick in 0..BURST {
            inbox_tx.push((k, tick)).expect("the inbox is open");
        }
        changes.take(|id| sum = sum.wrapping_add(id.index() as u64));
        inbox.drain(Budget::UNLIMITED, |(_, tick)| sum = sum.wrapping_add(*tick));
        black_box(sum);
    };
    measure(name, advisory, frame)
}

/// A `core/rows_*` workload: `cells` cells, `stored` of each kind stored
/// a frame.
fn rows(name: &str, advisory: bool, cells: usize, stored: usize) -> WorkloadRun {
    let changes = Changes::new(cells, || {});
    let half = cells / 2;
    // No starting value equals a later store, which would skip it.
    let (latest, mut latest_tx): (Vec<_>, Vec<_>) =
        (0..half).map(|_| Latest::new(&changes, u64::MAX)).unzip();
    let (shared, mut shared_tx): (Vec<_>, Vec<_>) = (0..half)
        .map(|_| Shared::new(&changes, [u64::MAX; 8]))
        .unzip();
    let mut rows = Rows::new(&changes);
    for (latest, shared) in latest.iter().zip(&shared) {
        black_box(rows.latest(latest) ^ rows.shared(shared)[7]);
    }
    let mut sum = 0_u64;
    let frame = |k: u64| {
        let first = k as usize * stored;
        for n in 0..stored {
            let cell = (first + n) % half;
            latest_tx[cell].store(k);
            shared_tx[cell].store([k; 8]);
        }
        rows.take(|id| sum = sum.wrapping_add(id.index() as u64));
        for _ in 0..2 {
            for n in 0..stored {
                let cell = (first + n) % half;
                sum = sum.wrapping_add(rows.latest(&latest[cell]) ^ rows.shared(&shared[cell])[7]);
            }
        }
        black_box(sum);
    };
    measure(name, advisory, frame)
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
