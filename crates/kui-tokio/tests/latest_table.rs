//! Functional, fixed-capacity, and multi-thread concurrency tests for
//! [`kui_tokio::LatestTable`] (MT-34).

use std::sync::{Arc, Barrier};
use std::thread;

use kui_core::cells::Words;
use kui_core::latest_map::DenseKey;
use kui_tokio::latest_table::{LatestTable, OutOfRange};

/// Custom dense key (e.g., an option contract slot index).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContractSlot(u16);

impl DenseKey for ContractSlot {
    fn index(self) -> usize {
        usize::from(self.0)
    }

    fn from_index(index: usize) -> Self {
        Self(index as u16)
    }
}

/// Four-word quote snapshot matching a live table row shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QuoteRow {
    bid_e4: i64,
    ask_e4: i64,
    sizes: u64,
    stamp_ns: u64,
}

impl Words for QuoteRow {
    const WORDS: usize = 4;

    fn to_words(self) -> [u64; 4] {
        [
            self.bid_e4.cast_unsigned(),
            self.ask_e4.cast_unsigned(),
            self.sizes,
            self.stamp_ns,
        ]
    }

    fn from_words(w: [u64; 4]) -> Self {
        Self {
            bid_e4: w[0].cast_signed(),
            ask_e4: w[1].cast_signed(),
            sizes: w[2],
            stamp_ns: w[3],
        }
    }
}

#[test]
fn fixed_capacity_contract_empty_unknown_clear_and_no_truncation() {
    let (table, mut tx) = LatestTable::<ContractSlot, QuoteRow>::new(4);
    assert_eq!(table.capacity(), 4);
    assert_eq!(tx.capacity(), 4);

    // Every valid slot starts empty; unknown keys past capacity read None.
    for i in 0..4 {
        assert_eq!(table.get(ContractSlot(i)), None);
        assert_eq!(tx.get(ContractSlot(i)), None);
    }
    assert_eq!(table.get(ContractSlot(4)), None);
    assert_eq!(table.get(ContractSlot(u16::MAX)), None);

    // Writing an out-of-range key returns OutOfRange without panicking or truncating.
    let q1 = QuoteRow {
        bid_e4: 100_0000,
        ask_e4: 100_0500,
        sizes: 0x000a | (0x0014 << 32),
        stamp_ns: 1,
    };
    assert_eq!(
        tx.set(ContractSlot(4), q1),
        Err(OutOfRange {
            index: 4,
            capacity: 4
        })
    );
    assert_eq!(
        tx.clear(ContractSlot(9)),
        Err(OutOfRange {
            index: 9,
            capacity: 4
        })
    );
    // Out-of-range writes did not touch slot 0 (no silent modulo wrap).
    assert_eq!(table.get(ContractSlot(0)), None);

    // Normal set, overwrite, reader minting, and clone sharing.
    tx.set(ContractSlot(1), q1).expect("in range");
    let clone = table.clone();
    let minted = tx.reader();
    assert_eq!(table.get(ContractSlot(1)), Some(q1));
    assert_eq!(clone.get(ContractSlot(1)), Some(q1));
    assert_eq!(minted.get(ContractSlot(1)), Some(q1));
    assert_eq!(tx.get(ContractSlot(1)), Some(q1));

    // set_all validates every key before writing any slot (no partial write).
    let q2 = QuoteRow {
        bid_e4: 200_0000,
        ask_e4: 200_1000,
        sizes: 0x0005 | (0x0008 << 32),
        stamp_ns: 2,
    };
    assert_eq!(
        tx.set_all(&[(ContractSlot(0), q2), (ContractSlot(4), q2)]),
        Err(OutOfRange {
            index: 4,
            capacity: 4
        })
    );
    assert_eq!(table.get(ContractSlot(0)), None, "no partial write");

    // Valid set_all writes every entry in the batch.
    tx.set_all(&[(ContractSlot(0), q1), (ContractSlot(3), q2)])
        .expect("in range");
    assert_eq!(table.get(ContractSlot(0)), Some(q1));
    assert_eq!(table.get(ContractSlot(3)), Some(q2));

    // Clear returns true once, false when already empty.
    assert_eq!(tx.clear(ContractSlot(1)), Ok(true));
    assert_eq!(table.get(ContractSlot(1)), None);
    assert_eq!(tx.clear(ContractSlot(1)), Ok(false));

    // clear_all resets every slot back to empty.
    tx.clear_all();
    for i in 0..4 {
        assert_eq!(table.get(ContractSlot(i)), None);
    }

    // Values written before dropping the writer remain readable.
    tx.set(ContractSlot(2), q2).expect("in range");
    drop(tx);
    assert_eq!(table.get(ContractSlot(2)), Some(q2));
}

#[test]
fn with_initial_populates_every_slot_and_preserves_unknown_key_contract() {
    let (table, mut tx) = LatestTable::<u16, (u64, u64)>::with_initial(3, (7, 9));
    for k in 0..3 {
        assert_eq!(table.get(k), Some((7, 9)));
    }
    assert_eq!(table.get(3), None);
    tx.clear(1).expect("in range");
    assert_eq!(table.get(0), Some((7, 9)));
    assert_eq!(table.get(1), None);
    assert_eq!(table.get(2), Some((7, 9)));
}

#[test]
#[should_panic(expected = "a latest table holds 1 to u32::MAX keys")]
fn zero_capacity_panics() {
    let _ = LatestTable::<u16, u64>::new(0);
}

#[test]
fn error_display_names_index_and_capacity() {
    let err = OutOfRange {
        index: 12,
        capacity: 8,
    };
    let text = err.to_string();
    assert!(text.contains("12") && text.contains('8'), "{text}");
}

/// One writer and four concurrent reader threads racing on 1-, 2-, 3-, and
/// 4-word tables: no reader ever observes a torn value or a value going
/// backward on any key.
#[test]
fn multi_reader_threads_never_observe_torn_reads_across_all_widths() {
    const KEYS: u16 = 8;
    const UPDATES: u64 = 40_000;
    const READERS: usize = 4;

    fn run_width<const N: usize>()
    where
        [u64; N]: Words,
    {
        let (table, mut tx) = LatestTable::<u16, [u64; N]>::new(usize::from(KEYS));
        let start = Arc::new(Barrier::new(READERS + 1));

        let readers: Vec<_> = (0..READERS)
            .map(|_| {
                let table = table.clone();
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    let mut last = [0_u64; KEYS as usize];
                    start.wait();
                    loop {
                        let mut all_done = true;
                        for key in 0..KEYS {
                            let idx = usize::from(key);
                            if let Some(words) = table.get(key) {
                                let expected = words[0];
                                assert!(
                                    expected >= 1 && words.iter().all(|&w| w == expected),
                                    "width {N}, key {key}: torn read {words:?}"
                                );
                                assert!(
                                    expected >= last[idx],
                                    "width {N}, key {key}: went back from {} to {expected}",
                                    last[idx]
                                );
                                last[idx] = expected;
                            }
                            if last[idx] < UPDATES {
                                all_done = false;
                            }
                        }
                        if all_done {
                            break;
                        }
                    }
                })
            })
            .collect();

        start.wait();
        for seq in 1..=UPDATES {
            for key in 0..KEYS {
                tx.set(key, [seq; N]).expect("in range");
            }
        }
        for reader in readers {
            reader.join().expect("reader thread");
        }
        for key in 0..KEYS {
            assert_eq!(table.get(key), Some([UPDATES; N]));
        }
    }

    run_width::<1>();
    run_width::<2>();
    run_width::<3>();
    run_width::<4>();
}

/// Concurrent readers alongside periodic `clear_all` and rewrites observe
/// either `None` or a whole, never-zero value for both 1-word and 4-word
/// payloads.
#[test]
fn concurrent_readers_with_clear_and_rewrite_never_tear() {
    const ROUNDS: u64 = 5_000;
    let (table_1w, mut tx_1w) = LatestTable::<u16, u64>::new(4);
    let (table_4w, mut tx_4w) = LatestTable::<u16, [u64; 4]>::new(4);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let readers: Vec<_> = (0..3)
        .map(|_| {
            let t1 = table_1w.clone();
            let t4 = table_4w.clone();
            let done = Arc::clone(&done);
            thread::spawn(move || {
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    for k in 0..4_u16 {
                        if let Some(v) = t1.get(k) {
                            assert!(v >= 1, "uninitialized 1w read: {v}");
                        }
                        if let Some(v) = t4.get(k) {
                            assert!(v[0] >= 1 && v.iter().all(|&w| w == v[0]), "torn 4w: {v:?}");
                        }
                    }
                }
            })
        })
        .collect();

    for r in 1..=ROUNDS {
        for k in 0..4_u16 {
            tx_1w.set(k, r).expect("in range");
            tx_4w.set(k, [r; 4]).expect("in range");
        }
        if r % 32 == 0 {
            tx_1w.clear_all();
            tx_4w.clear_all();
        }
    }
    tx_1w.set(0, ROUNDS + 1).expect("in range");
    tx_4w.set(0, [ROUNDS + 1; 4]).expect("in range");
    done.store(true, std::sync::atomic::Ordering::Release);
    for reader in readers {
        reader.join().expect("reader thread");
    }
    assert_eq!(table_1w.get(0), Some(ROUNDS + 1));
    assert_eq!(table_4w.get(0), Some([ROUNDS + 1; 4]));
}
