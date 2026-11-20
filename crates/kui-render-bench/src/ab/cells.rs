//! The state model's workloads (`kui-render-bench ab`'s `core/`).
//!
//! - `core/cell_store`: per frame, a store and a read of each cell kind of
//!   `kui-core` (a `Local` edit, a `Latest` store and read, a `Shared`
//!   publication recycled in place and read), the frame's pins of both
//!   off-thread cells, one inbox burst of 64 ticks pushed and drained
//!   whole, and the changed bits taken. Writer and reader run on this
//!   thread, so the counts are the cells' own work with no other thread's
//!   timing in them; the wake is a counter.
//!
//! One measured interval covers every measured frame, as the host's
//! workloads do: a frame is a few hundred instructions, so the counters'
//! own system calls would be a large share of a per-frame interval.

use std::hint::black_box;

use kui_core::cells::{Changes, Latest, Local, Pins, Shared};
use kui_core::inbox::{Budget, Inbox, Overflow};

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};

/// Unmeasured frames before the measured ones.
const WARMUP: u64 = 600;
/// Measured frames.
const FRAMES: u64 = 2_400;
/// Ticks pushed and drained per frame.
const BURST: u64 = 64;

/// The workloads, in report order.
pub const NAMES: [&str; 1] = ["core/cell_store"];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    assert_eq!(name, NAMES[0], "no core workload is named {name}");
    let changes = Changes::new(64, || {});
    let mut local = Local::new([0_u64; 4]);
    let (latest, mut latest_tx) = Latest::new(&changes, (0.0_f64, 0_u64));
    let (shared, mut shared_tx) = Shared::new(&changes, vec![0_u64; 64]);
    let (mut inbox, inbox_tx) = Inbox::new(&changes, 256, Overflow::Block);
    let mut pins = Pins::new(8);
    let mut sum = 0_u64;
    let mut frame = |k: u64| {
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
        sum = sum.wrapping_add(pins.shared(&shared)[0] + pins.latest(&latest).1);
        for tick in 0..BURST {
            inbox_tx.push((k, tick)).expect("the inbox is open");
        }
        changes.take(|id| sum = sum.wrapping_add(id.index() as u64));
        inbox.drain(Budget::UNLIMITED, |(_, tick)| sum = sum.wrapping_add(*tick));
        pins.clear();
        black_box(sum);
    };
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
