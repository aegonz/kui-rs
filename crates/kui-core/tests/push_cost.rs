//! The cost of one uncontended write, in release (design.md step 1's
//! budget: an `Inbox` push or a `Latest` store at most 50 ns). A reading,
//! not a gate: it depends on the machine and its load, so it is ignored by
//! default and printed when run:
//!
//! ```text
//! cargo test --locked --release -p kui-core --test push_cost -- --ignored --nocapture
//! ```

use std::hint::{black_box, spin_loop};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_core::cells::{Changes, Latest, Rows, Shared};
use kui_core::inbox::{Budget, Inbox, Merge};
use kui_core::latest_map::LatestMap;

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
    let (mut inbox, tx) = Inbox::new(&changes, BATCH as usize, Merge::Never);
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
    let (shared, mut shared_tx) = Shared::new(&changes, [0_u64; 8]);
    // A window's reads are its row table's (the off-thread read is gone).
    let rows = Rows::new(&changes);
    let read = per_write(|_| {
        let start = Instant::now();
        for _ in 0..BATCH {
            black_box(rows.latest(&latest));
        }
        start.elapsed()
    });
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
            black_box(rows.shared(&shared)[0]);
        }
        start.elapsed()
    });
    println!(
        "uncontended ns per op (median of {RUNS}): inbox push {push:.1}, latest store {store:.1}, \
         latest row read {read:.1}, shared store {publish:.1}, shared row read {claim:.1}"
    );
}

/// F-272's paths: a push into an inbox that merges it (each push folds
/// into the tail: a key compare and two ORs under the lock) and one whose
/// merge refuses it (the fold called, then a slot), a latest map's `set`,
/// and a map drain of 1,000 dirty keys (the halves swapped under the lock,
/// then applied), whole and cut to 16 keys by a count budget (the other
/// 984 handed back under the lock).
#[test]
#[ignore = "a timing reading; run with --ignored in release"]
fn merge_and_latest_map_costs() {
    fn fold(tail: &mut (u64, u64), new: &mut (u64, u64)) -> bool {
        if tail.0 != new.0 {
            return false;
        }
        tail.1 |= new.1;
        true
    }
    let changes = Changes::new(64, || {});
    let (mut inbox, tx) = Inbox::new(&changes, BATCH as usize, Merge::Tail(fold));
    let mut timed = |key: fn(u64) -> u64| {
        per_write(|round| {
            let start = Instant::now();
            for k in 0..BATCH {
                tx.push(black_box((key(k), round ^ k))).unwrap();
            }
            let spent = start.elapsed();
            changes.take(|_| {});
            inbox.drain(Budget::UNLIMITED, |event| {
                black_box(event);
            });
            spent
        })
    };
    let merged = timed(|_| 7);
    let refused = timed(|k| k);
    let (mut map, map_tx) = LatestMap::<u32, (f64, u64)>::new(&changes, 1_000, (0.0, 0));
    let set = per_write(|round| {
        let start = Instant::now();
        for k in 0..BATCH {
            map_tx
                .set(black_box((k % 1_000) as u32), (k as f64, round))
                .unwrap();
        }
        let spent = start.elapsed();
        changes.take(|_| {});
        map.drain(Budget::UNLIMITED, |key, value| {
            black_box((key, value));
        });
        spent
    });
    let mut drains = |budget: Budget| {
        let mut runs: Vec<f64> = (0..RUNS)
            .map(|_| {
                let mut total = Duration::ZERO;
                for round in 0..50_u64 {
                    for key in 0..1_000 {
                        map_tx.set(key, (0.0, round)).unwrap();
                    }
                    changes.take(|_| {});
                    let start = Instant::now();
                    map.drain(budget, |key, value| {
                        black_box((key, value));
                    });
                    total += start.elapsed();
                    map.drain(Budget::UNLIMITED, |key, value| {
                        black_box((key, value));
                    });
                }
                total.as_secs_f64() * 1e6 / 50.0
            })
            .collect();
        runs.sort_by(f64::total_cmp);
        runs[RUNS / 2]
    };
    let whole = drains(Budget::UNLIMITED);
    let cut = drains(Budget::events(16));
    println!(
        "uncontended ns per op (median of {RUNS}): merging push {merged:.1}, refused-merge push \
         {refused:.1}, latest map set {set:.1}; a map drain of 1,000 dirty keys {whole:.2} us, \
         cut to 16 by its budget {cut:.2} us"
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

/// The drain's bar as the app meets it: all 4,096 cells stored by a feed
/// thread, so each cell's line comes from another core. Two sets: half
/// one-word `Latest` and half `Shared`; and four-word `Latest`s, which take
/// the sequence lock. The median of 300 drains.
#[test]
#[ignore = "a timing reading; run with --ignored in release"]
fn drain_costs_with_a_feed_thread() {
    let changes = Changes::new(4_096, || {});
    let (latest, mut latest_tx): (Vec<_>, Vec<_>) =
        (0..2_048).map(|_| Latest::new(&changes, u64::MAX)).unzip();
    let (shared, mut shared_tx): (Vec<_>, Vec<_>) = (0..2_048)
        .map(|_| Shared::new(&changes, [u64::MAX; 8]))
        .unzip();
    let mixed = drain_with_a_feed(
        &changes,
        |rows| {
            for (latest, shared) in latest.iter().zip(&shared) {
                black_box(rows.latest(latest) ^ rows.shared(shared)[7]);
            }
        },
        |k| {
            for tx in &mut latest_tx {
                tx.store(k);
            }
            for tx in &mut shared_tx {
                tx.store([k; 8]);
            }
        },
    );
    let changes = Changes::new(4_096, || {});
    let (wide, mut wide_tx): (Vec<_>, Vec<_>) = (0..4_096)
        .map(|_| Latest::new(&changes, [u64::MAX; 4]))
        .unzip();
    let four_words = drain_with_a_feed(
        &changes,
        |rows| {
            for cell in &wide {
                black_box(rows.latest(cell));
            }
        },
        |k| {
            for tx in &mut wide_tx {
                tx.store([k; 4]);
            }
        },
    );
    println!(
        "4,096 cells all changed by a feed thread, us a drain (median of 300): \
         one-word Latest + Shared {mixed:.2}, four-word Latest {four_words:.2}"
    );
}

/// The median time of 300 drains of `changes`, each after `store_all`
/// stored every cell on another thread.
fn drain_with_a_feed(
    changes: &Changes,
    first_reads: impl Fn(&Rows),
    mut store_all: impl FnMut(u64) + Send,
) -> f64 {
    const DRAINS: u64 = 300;
    let mut rows = Rows::new(changes);
    first_reads(&rows);
    let (asked, stored) = (&AtomicU64::new(0), &AtomicU64::new(0));
    let mut drains = Vec::with_capacity(DRAINS as usize);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            for round in 1..=DRAINS {
                while asked.load(Ordering::Acquire) != round {
                    spin_loop();
                }
                store_all(round);
                stored.store(round, Ordering::Release);
            }
        });
        for round in 1..=DRAINS {
            asked.store(round, Ordering::Release);
            while stored.load(Ordering::Acquire) != round {
                spin_loop();
            }
            let start = Instant::now();
            let mut reported = 0;
            rows.take(|_| reported += 1);
            drains.push(start.elapsed().as_secs_f64() * 1e6);
            assert_eq!(reported, changes.capacity());
        }
    });
    drains.sort_by(f64::total_cmp);
    drains[drains.len() / 2]
}

/// The retire pass: `n` cells made for two windows, each read in window B
/// through its own subscription, and every subscription dropped in one
/// frame, so the next drain releases `n` slots and frees `n` ids. Beside
/// it, the drain of the same cells all stored and none ended. Medians of
/// 201 frames.
#[test]
#[ignore = "a timing reading; run with --ignored in release"]
fn retire_pass_costs() {
    for n in [64_usize, 1_024, 4_096] {
        let (a, b) = (Changes::new(n, || {}), Changes::new(n, || {}));
        let mut rows = Rows::new(&b);
        let mut cells: Vec<_> = (0..n as u64)
            .map(|value| Latest::with_windows(&a, 2, value))
            .collect();
        let (mut ended, mut stored) = (Vec::new(), Vec::new());
        for frame in 1..=201_u64 {
            let subs: Vec<_> = cells
                .iter()
                .map(|(cell, _)| cell.subscribe(&b).expect("a free slot"))
                .collect();
            rows.take(|_| {});
            for sub in &subs {
                black_box(rows.latest(sub));
            }
            for (value, (_, tx)) in (frame * 100_000..).zip(&mut cells) {
                tx.store(value);
            }
            let start = Instant::now();
            assert!(rows.take(|_| {}));
            stored.push(start.elapsed().as_secs_f64() * 1e6);
            drop(subs);
            let start = Instant::now();
            assert!(rows.take(|_| {}));
            ended.push(start.elapsed().as_secs_f64() * 1e6);
        }
        ended.sort_by(f64::total_cmp);
        stored.sort_by(f64::total_cmp);
        println!(
            "{n} subscriptions ended: {:.2} us a drain ({:.1} ns each); {n} stored, none ended: {:.2} us",
            ended[100],
            ended[100] * 1e3 / n as f64,
            stored[100]
        );
    }
}
