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

use kui_core::cells::{Changes, Latest, Rows, Shared};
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

/// The window's drain ([`Rows::take`]) over `cells` cells, half `Latest`
/// and half `Shared`, with none, 1 % or all of them stored since the last
/// drain (the stores are outside the timing): the median over [`RUNS`] of
/// the mean of 50 drains. Then a read of a cell from its row. The design's
/// budget for a drain is 50 us.
#[test]
#[ignore = "a timing reading; run with --ignored in release"]
fn drain_costs() {
    for cells in [1_024, 4_096] {
        let changes = Changes::new(cells, || {});
        let half = cells / 2;
        let (latest, mut latest_tx): (Vec<_>, Vec<_>) =
            (0..half).map(|_| Latest::new(&changes, u64::MAX)).unzip();
        let (shared, mut shared_tx): (Vec<_>, Vec<_>) = (0..half)
            .map(|_| Shared::new(&changes, [u64::MAX; 8]))
            .unzip();
        let mut rows = Rows::new(&changes);
        let read_all = |rows: &Rows| {
            for (latest, shared) in latest.iter().zip(&shared) {
                black_box(rows.latest(latest) ^ rows.shared(shared)[7]);
            }
        };
        // The first reads give every cell its row.
        read_all(&rows);
        let mut k = 0_u64;
        for (name, stored) in [("none", 0), ("1 %", half / 100), ("all", half)] {
            let mut runs: Vec<f64> = (0..RUNS)
                .map(|_| {
                    let mut spent = Duration::ZERO;
                    for _ in 0..50 {
                        k += 1;
                        for n in 0..stored {
                            let cell = (k as usize * stored + n) % half;
                            latest_tx[cell].store(k);
                            shared_tx[cell].store([k; 8]);
                        }
                        let start = Instant::now();
                        rows.take(|id| {
                            black_box(id);
                        });
                        spent += start.elapsed();
                    }
                    spent.as_secs_f64() * 1e6 / 50.0
                })
                .collect();
            runs.sort_by(f64::total_cmp);
            println!(
                "cells {cells}, {name} changed ({} cells): {:.2} us a drain",
                2 * stored,
                runs[RUNS / 2]
            );
        }
        let start = Instant::now();
        for _ in 0..100 {
            read_all(&rows);
        }
        let read = start.elapsed().as_secs_f64() * 1e9 / (100 * cells) as f64;
        println!("cells {cells}: {read:.1} ns a read from its row");
    }
}
