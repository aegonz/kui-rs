//! loom models of [`LatestTable`] (MT-34) and the shared `kui-core`
//! [`WordGroup`] seqlock (`crates/kui-core/src/cells/seqlock.rs`).
//!
//! Each model explores every thread interleaving up to `LOOM_MAX_PREEMPTIONS=3`,
//! including stale loads permitted by the C++11/Rust memory model, and verifies:
//! - zero torn reads across concurrent writer and readers for single-word
//!   (`u64`) and multi-word (`[u64; 2]`, `[u64; 4]`) values;
//! - empty slots never return uninitialized zero words;
//! - cross-thread linearizability: two concurrent reader threads on a one-word
//!   key, and two reader threads ordered by a hand-off on a multi-word key
//!   (where two simultaneously spinning readers would exceed loom's branch
//!   limit, as noted in `loom_probe.rs`), never regress or observe torn values;
//! - linearizability across `write -> clear -> rewrite` transitions (once a
//!   post-rewrite value is observed, a later read never regresses to the prior
//!   `clear`'s `None` or to an earlier value);
//! - slot isolation across distinct keys with two concurrent reader threads;
//! - outcome coverage (every race state the model checks was actually reached).
//!
//! This crate compiles only under `cfg(loom)`. It includes `kui-core`'s shipped
//! `seqlock.rs`, `kui-tokio`'s `sync.rs`, and `kui-tokio`'s `latest_table.rs`
//! by path so loom instruments every atomic load and store in both layers.
//! Run from the workspace root at the gate's bound:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-tokio --test loom_latest_table
//! ```

#![cfg(loom)]

#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code)]
#[path = "../../kui-core/src/cells/seqlock.rs"]
mod seqlock;

#[allow(dead_code)]
#[path = "../src/latest_table.rs"]
mod latest_table;

/// `src/sync.rs` counts the outbox's race branches through `crate::reached`;
/// the latest table takes none of them.
mod reached {
    pub(crate) const fn count(_: crate::sync::Branch) {}
}

use std::cell::Cell;

use latest_table::LatestTable;
use loom::sync::Arc;
use loom::sync::atomic::{AtomicU64, Ordering};
use loom::thread;

/// Outcomes observed across all interleavings of one model. loom runs every
/// thread as a coroutine on the test's own OS thread, so thread-local counters
/// are invisible to loom and add no synchronization.
mod outcomes {
    use super::Cell;

    thread_local! {
        static MASK: Cell<u8> = const { Cell::new(0) };
        static RUNS: Cell<u64> = const { Cell::new(0) };
    }

    pub(crate) fn reset() {
        MASK.with(|m| m.set(0));
        RUNS.with(|r| r.set(0));
    }

    pub(crate) fn tick() {
        RUNS.with(|r| r.set(r.get() + 1));
    }

    pub(crate) fn record(bit: u8) {
        MASK.with(|m| m.set(m.get() | (1 << bit)));
    }

    #[track_caller]
    pub(crate) fn assert_bits(name: &str, want_mask: u8) {
        let got = MASK.with(Cell::get);
        let runs = RUNS.with(Cell::get);
        assert_eq!(
            got & want_mask,
            want_mask,
            "{name}: missed race outcomes (got {got:#04b}, want {want_mask:#04b}, runs {runs})"
        );
        eprintln!("{name}: {runs} interleavings, outcomes {got:#04b}");
    }
}

/// Assert every word in `words` is equal and in `1..=2`, returning its rank
/// (`0` for `None`, `1` or `2` for `Some`).
#[track_caller]
fn check_whole_012<const N: usize>(val: Option<[u64; N]>) -> u64 {
    match val {
        None => {
            outcomes::record(0);
            0
        }
        Some(words) => {
            assert!(
                (words[0] == 1 || words[0] == 2) && words.iter().all(|&w| w == words[0]),
                "torn or uninitialized read: {words:?}"
            );
            outcomes::record(words[0] as u8);
            words[0]
        }
    }
}

/// Assert every word in `words` is equal and in `1..=3` (for a slot pre-filled
/// with `1`), returning its value.
#[track_caller]
fn check_whole_123<const N: usize>(val: Option<[u64; N]>) -> u64 {
    let words = val.expect("pre-populated slot must not read None");
    assert!(
        (1..=3).contains(&words[0]) && words.iter().all(|&w| w == words[0]),
        "torn or unexpected read: {words:?}"
    );
    outcomes::record((words[0] - 1) as u8);
    words[0]
}

/// Single-word (`u64`) fast path with TWO concurrent reader threads and one
/// writer thread on the same key: steady one-word writes never spin, so loom
/// explores both readers racing the writer concurrently and verifies neither
/// observes an invalid value and every value (`1`, `2`, `3`) is reached.
#[test]
fn single_word_two_readers_same_key_stay_wait_free() {
    outcomes::reset();
    loom::model(|| {
        outcomes::tick();
        let (table, mut tx) = LatestTable::<u16, u64>::with_initial(2, 1);
        let r1 = {
            let table = table.clone();
            thread::spawn(move || {
                let v = table.get(0).expect("populated");
                assert!((1..=3).contains(&v), "unexpected 1-word value: {v}");
                outcomes::record((v - 1) as u8);
            })
        };
        let r2 = {
            let table = table.clone();
            thread::spawn(move || {
                let v = table.get(0).expect("populated");
                assert!((1..=3).contains(&v), "unexpected 1-word value: {v}");
                outcomes::record((v - 1) as u8);
            })
        };
        tx.set(0, 2).expect("in range");
        tx.set(0, 3).expect("in range");
        r1.join().expect("reader 1");
        r2.join().expect("reader 2");
        assert_eq!(table.get(0), Some(3));
        assert_eq!(table.get(1), Some(1));
    });
    outcomes::assert_bits("two readers 1-word same key", 0b111);
}

/// Multi-word cross-thread linearizability with TWO reader threads on the same
/// key: reader 1 reads key 0 and hands off what it saw (`Release`); reader 2
/// observes the hand-off (`Acquire`) and reads key 0 itself. Because reader 1
/// has finished its read before reader 2 begins, the two readers never spin
/// simultaneously (avoiding loom's voluntary-yield branch limit), while still
/// racing the writer across three threads. Reader 2 never tears and never sees
/// an older value than reader 1.
#[test]
fn multi_word_two_readers_cross_thread_monotonicity() {
    const UNSET: u64 = u64::MAX;
    outcomes::reset();
    loom::model(|| {
        outcomes::tick();
        let (table, mut tx) = LatestTable::<u16, [u64; 2]>::new(2);
        let handoff = Arc::new(AtomicU64::new(UNSET));
        let r1 = {
            let (table, handoff) = (table.clone(), Arc::clone(&handoff));
            thread::spawn(move || {
                let seen = check_whole_012(table.get(0));
                handoff.store(seen, Ordering::Release);
            })
        };
        let r2 = {
            let (table, handoff) = (table.clone(), Arc::clone(&handoff));
            thread::spawn(move || {
                let first = handoff.load(Ordering::Acquire);
                if first != UNSET {
                    let second = check_whole_012(table.get(0));
                    assert!(
                        second >= first,
                        "reader 2 regressed from reader 1's {first} to {second}"
                    );
                }
            })
        };
        tx.set(0, [1; 2]).expect("in range");
        tx.set(0, [2; 2]).expect("in range");
        r1.join().expect("reader 1");
        r2.join().expect("reader 2");
        assert_eq!(table.get(0), Some([2; 2]));
        assert_eq!(table.get(1), None);
    });
    outcomes::assert_bits("two readers 2-word cross-thread", 0b111);
}

/// Max-width (4-word) slot starting empty (`None -> [1; 4] -> [2; 4]`): the
/// writer stores first so every read races a store already in flight (matching
/// `kui-core`'s `loom_cells.rs`), proving zero torn reads and monotone reads.
#[test]
fn four_word_from_empty_never_tears() {
    outcomes::reset();
    loom::model(|| {
        outcomes::tick();
        let (table, mut tx) = LatestTable::<u16, [u64; 4]>::new(2);
        let reader = {
            let table = table.clone();
            thread::spawn(move || {
                let first = check_whole_012(table.get(0));
                let second = check_whole_012(table.get(0));
                assert!(second >= first, "went back from {first} to {second}");
            })
        };
        tx.set(0, [1; 4]).expect("in range");
        tx.set(0, [2; 4]).expect("in range");
        reader.join().expect("reader");
        assert_eq!(table.get(0), Some([2; 4]));
    });
    outcomes::assert_bits("4-word from empty", 0b111);
}

/// Max-width (4-word) populated slot (`[1; 4] -> [2; 4] -> [3; 4]`) run from
/// both thread-start orders (loom 0.7.2 keeps one last access per atomic):
/// pre-populating ensures the reader loads `words[0..4]` even when scheduled
/// first, so DPOR explores every read/write conflict in both orders.
fn four_word_populated_model(writer_first: bool) {
    outcomes::reset();
    loom::model(move || {
        outcomes::tick();
        let (table, mut tx) = LatestTable::<u16, [u64; 4]>::with_initial(2, [1; 4]);
        let read = {
            let table = table.clone();
            move || {
                let first = check_whole_123(table.get(0));
                let second = check_whole_123(table.get(0));
                assert!(second >= first, "went back from {first} to {second}");
            }
        };
        let mut write = move || {
            tx.set(0, [2; 4]).expect("in range");
            tx.set(0, [3; 4]).expect("in range");
        };
        if writer_first {
            let reader = thread::spawn(read);
            write();
            reader.join().expect("reader");
        } else {
            let writer = thread::spawn(write);
            read();
            writer.join().expect("writer");
        }
        assert_eq!(table.get(0), Some([3; 4]));
    });
    outcomes::assert_bits(
        if writer_first {
            "4-word populated writer first"
        } else {
            "4-word populated reader first"
        },
        0b111,
    );
}

#[test]
fn four_word_populated_never_tears_writer_first() {
    four_word_populated_model(true);
}

#[test]
fn four_word_populated_never_tears_reader_first() {
    four_word_populated_model(false);
}

/// Rank for the `Some(1) -> None (clear) -> Some(2)` transition.
#[track_caller]
fn rank_clear_rewrite_1w(val: Option<u64>) -> u8 {
    match val {
        Some(1) => {
            outcomes::record(0);
            0
        }
        None => {
            outcomes::record(1);
            1
        }
        Some(2) => {
            outcomes::record(2);
            2
        }
        other => panic!("unexpected 1-word read: {other:?}"),
    }
}

/// Single-word (`u64`) fast path: key 0 starts populated with `1`, then the
/// writer clears it and rewrites `2`, while a reader reads twice. The reader
/// must observe a linearizable order (`Some(1) <= None <= Some(2)`): once it
/// sees `Some(2)` it can never regress to the earlier `clear`'s `None`.
fn single_word_clear_rewrite_model(writer_first: bool) {
    outcomes::reset();
    loom::model(move || {
        outcomes::tick();
        let (table, mut tx) = LatestTable::<u16, u64>::new(2);
        tx.set(0, 1).expect("in range");
        let read = {
            let table = table.clone();
            move || {
                let first = rank_clear_rewrite_1w(table.get(0));
                let second = rank_clear_rewrite_1w(table.get(0));
                assert!(
                    second >= first,
                    "1-word read regressed from rank {first} to {second}"
                );
            }
        };
        let mut write = move || {
            assert_eq!(tx.clear(0), Ok(true));
            tx.set(0, 2).expect("in range");
        };
        if writer_first {
            let reader = thread::spawn(read);
            write();
            reader.join().expect("reader");
        } else {
            let writer = thread::spawn(write);
            read();
            writer.join().expect("writer");
        }
        assert_eq!(table.get(0), Some(2));
    });
    outcomes::assert_bits(
        if writer_first {
            "1-word clear+rewrite writer first"
        } else {
            "1-word clear+rewrite reader first"
        },
        0b111,
    );
}

#[test]
fn single_word_clear_and_rewrite_is_linearizable_writer_first() {
    single_word_clear_rewrite_model(true);
}

#[test]
fn single_word_clear_and_rewrite_is_linearizable_reader_first() {
    single_word_clear_rewrite_model(false);
}

/// Rank for the multi-word `Some([1; 2]) -> None (clear) -> Some([2; 2])`
/// transition.
#[track_caller]
fn rank_clear_rewrite_2w(val: Option<[u64; 2]>) -> u8 {
    match val {
        Some([1, 1]) => {
            outcomes::record(0);
            0
        }
        None => {
            outcomes::record(1);
            1
        }
        Some([2, 2]) => {
            outcomes::record(2);
            2
        }
        other => panic!("torn or unexpected 2-word read: {other:?}"),
    }
}

/// Multi-word (`[u64; 2]`): key 0 starts populated with `[1; 2]`, then the
/// writer clears it and rewrites `[2; 2]`, while a reader reads twice.
fn multi_word_clear_rewrite_model(writer_first: bool) {
    outcomes::reset();
    loom::model(move || {
        outcomes::tick();
        let (table, mut tx) = LatestTable::<u16, [u64; 2]>::new(2);
        tx.set(0, [1; 2]).expect("in range");
        let read = {
            let table = table.clone();
            move || {
                let first = rank_clear_rewrite_2w(table.get(0));
                let second = rank_clear_rewrite_2w(table.get(0));
                assert!(
                    second >= first,
                    "2-word read regressed from rank {first} to {second}"
                );
            }
        };
        let mut write = move || {
            assert_eq!(tx.clear(0), Ok(true));
            tx.set(0, [2; 2]).expect("in range");
        };
        if writer_first {
            let reader = thread::spawn(read);
            write();
            reader.join().expect("reader");
        } else {
            let writer = thread::spawn(write);
            read();
            writer.join().expect("writer");
        }
        assert_eq!(table.get(0), Some([2; 2]));
    });
    outcomes::assert_bits(
        if writer_first {
            "2-word clear+rewrite writer first"
        } else {
            "2-word clear+rewrite reader first"
        },
        0b111,
    );
}

#[test]
fn multi_word_clear_and_rewrite_never_tears_or_goes_back_writer_first() {
    multi_word_clear_rewrite_model(true);
}

#[test]
fn multi_word_clear_and_rewrite_never_tears_or_goes_back_reader_first() {
    multi_word_clear_rewrite_model(false);
}

/// Slot isolation: writing key 0 concurrently never disturbs an independent
/// reader reading key 1.
#[test]
fn two_keys_are_independent_across_two_readers() {
    outcomes::reset();
    loom::model(|| {
        outcomes::tick();
        let (table, mut tx) = LatestTable::<u16, [u64; 2]>::new(2);
        tx.set(1, [10; 2]).expect("in range");
        let r0 = {
            let table = table.clone();
            thread::spawn(move || check_whole_012(table.get(0)))
        };
        let r1 = {
            let table = table.clone();
            thread::spawn(move || assert_eq!(table.get(1), Some([10; 2])))
        };
        tx.set(0, [1; 2]).expect("in range");
        tx.set(0, [2; 2]).expect("in range");
        r0.join().expect("reader 0");
        r1.join().expect("reader 1");
        assert_eq!(table.get(0), Some([2; 2]));
        assert_eq!(table.get(1), Some([10; 2]));
    });
    outcomes::assert_bits("two independent keys", 0b111);
}
