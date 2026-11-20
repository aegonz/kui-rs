//! The cost of one uncontended write, in release (design.md step 1's
//! budget: an `Inbox` push or a `Latest` store at most 50 ns). A reading,
//! not a gate: it depends on the machine and its load, so it is ignored by
//! default and printed when run:
//!
//! ```text
//! cargo test --locked --release -p kui-core --test push_cost -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::time::{Duration, Instant};

use kui_core::cells::{Changes, Latest, Shared};
use kui_core::inbox::{Budget, Inbox, Overflow};

/// Writes per timed batch; the inbox is drained between batches, outside
/// the timing.
const BATCH: u64 = 4_096;
const BATCHES: u64 = 256;
const RUNS: usize = 7;

/// The median over [`RUNS`] of the mean time per write.
fn per_write(mut batch: impl FnMut(u64) -> Duration) -> f64 {
    let mut runs: Vec<f64> = (0..RUNS)
        .map(|_| {
            let total: Duration = (0..BATCHES).map(&mut batch).sum();
            total.as_nanos() as f64 / (BATCH * BATCHES) as f64
        })
        .collect();
    runs.sort_by(f64::total_cmp);
    runs[RUNS / 2]
}

#[test]
#[ignore = "a timing reading; run with --ignored in release"]
fn uncontended_write_costs() {
    let changes = Changes::new(64, || {});
    let (mut inbox, tx) = Inbox::new(&changes, BATCH as usize, Overflow::Block);
    let push = per_write(|round| {
        let start = Instant::now();
        for k in 0..BATCH {
            tx.push(black_box((round, k))).unwrap();
        }
        let spent = start.elapsed();
        changes.take(|_| {});
        inbox.drain(Budget::UNLIMITED, |event| {
            black_box(event);
        });
        spent
    });
    let (latest, mut latest_tx) = Latest::new(&changes, (0.0_f64, 0_u64));
    let store = per_write(|round| {
        let start = Instant::now();
        for k in 0..BATCH {
            latest_tx.store(black_box((k as f64, round)));
        }
        let spent = start.elapsed();
        changes.take(|_| {});
        spent
    });
    let read = per_write(|_| {
        let start = Instant::now();
        for _ in 0..BATCH {
            black_box(latest.get());
        }
        start.elapsed()
    });
    let (shared, mut shared_tx) = Shared::new(&changes, [0_u64; 8]);
    let publish = per_write(|round| {
        let start = Instant::now();
        for k in 0..BATCH {
            shared_tx.store(black_box([round ^ k; 8]));
        }
        let spent = start.elapsed();
        changes.take(|_| {});
        spent
    });
    let claim = per_write(|_| {
        let start = Instant::now();
        for _ in 0..BATCH {
            black_box(shared.get()[0]);
        }
        start.elapsed()
    });
    println!(
        "uncontended ns per op (median of {RUNS}): inbox push {push:.1}, latest store {store:.1}, \
         latest read {read:.1}, shared store {publish:.1}, shared read {claim:.1}"
    );
}
