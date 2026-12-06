//! The multi-reader latest table's rows for `cargo perfcheck` (MT-34, RD:1039):
//!
//! - `latest_table/read_1w`: lock-free read of a one-word `u64` across a
//!   64-key table (each slot padded to a 128-byte cache line).
//! - `latest_table/read_4w`: lock-free read of a four-word `[u64; 4]` (the
//!   max `Words` width, matching a quote-book row) across a 64-key table.
//! - `latest_table/write_4w`: steady-state single-writer store of a four-word
//!   `[u64; 4]` across a 64-key table.
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample after a
//! warm-up, so its counts are exact (MT-34 exit: read < 100 ns, 0 allocs).

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_tokio::latest_table::{LatestTable, LatestTableTx};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Fixed key count (64 × 128 B = 8 KiB, fitting comfortably in L1 while
/// cycling across distinct cache-line-isolated slots).
const KEYS: usize = 64;
const KEY_MASK: u64 = (KEYS as u64) - 1;
/// Operations before each allocation sample.
const WARMUP: u64 = 4_096;
/// Operations in each allocation sample.
const SAMPLE: u64 = 65_536;

type Run = fn(&mut State, u64) -> Duration;

struct State {
    table_1w: LatestTable<u16, u64>,
    _tx_1w: LatestTableTx<u16, u64>,
    table_4w: LatestTable<u16, [u64; 4]>,
    tx_4w: LatestTableTx<u16, [u64; 4]>,
    seq: u64,
}

impl State {
    fn new() -> Self {
        let (table_1w, mut tx_1w) = LatestTable::<u16, u64>::new(KEYS);
        let (table_4w, mut tx_4w) = LatestTable::<u16, [u64; 4]>::new(KEYS);
        for key in 0..KEYS as u16 {
            let v = u64::from(key) + 1;
            tx_1w.set(key, v).expect("in range");
            tx_4w.set(key, [v, v + 1, v + 2, v + 3]).expect("in range");
        }
        Self {
            table_1w,
            _tx_1w: tx_1w,
            table_4w,
            tx_4w,
            seq: 1,
        }
    }

    fn read_1w(&mut self, iters: u64) -> Duration {
        let table = &self.table_1w;
        let start = Instant::now();
        let mut acc = 0_u64;
        for i in 0..iters {
            let key = (i & KEY_MASK) as u16;
            let val = table.get(black_box(key)).expect("populated");
            acc = acc.wrapping_add(val);
        }
        let elapsed = start.elapsed();
        black_box(acc);
        elapsed
    }

    fn read_4w(&mut self, iters: u64) -> Duration {
        let table = &self.table_4w;
        let start = Instant::now();
        let mut acc = 0_u64;
        for i in 0..iters {
            let key = (i & KEY_MASK) as u16;
            let words = table.get(black_box(key)).expect("populated");
            acc = acc.wrapping_add(words[0]).wrapping_add(words[3]);
        }
        let elapsed = start.elapsed();
        black_box(acc);
        elapsed
    }

    fn write_4w(&mut self, iters: u64) -> Duration {
        let tx = &mut self.tx_4w;
        let mut seq = self.seq;
        let start = Instant::now();
        for i in 0..iters {
            let key = (i & KEY_MASK) as u16;
            seq = seq.wrapping_add(1);
            tx.set(black_box(key), black_box([seq; 4]))
                .expect("in range");
        }
        let elapsed = start.elapsed();
        self.seq = seq;
        elapsed
    }

    fn sample(&mut self, run: Run) -> AllocTotals {
        run(self, WARMUP);
        let start = Snapshot::now();
        run(self, SAMPLE);
        let counts = Snapshot::now().since(start).region(0);
        AllocTotals {
            iters: SAMPLE,
            allocs: counts.allocs,
            deallocs: counts.deallocs,
            alloc_bytes: counts.alloc_bytes,
            dealloc_bytes: counts.dealloc_bytes,
        }
    }
}

fn latest_table(c: &mut Criterion) {
    let mut group = c.benchmark_group("latest_table");
    let rows: [(&str, Run); 3] = [
        ("read_1w", State::read_1w),
        ("read_4w", State::read_4w),
        ("write_4w", State::write_4w),
    ];
    for (id, run) in rows {
        // Made on the first call: listing the row builds nothing.
        let mut state: Option<State> = None;
        group.bench_function(id, move |b| {
            let state = state.get_or_insert_with(|| {
                let mut s = State::new();
                let totals = s.sample(run);
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(
                        &format!("latest_table/{id}"),
                        &totals
                    )
                );
                s
            });
            b.iter_custom(|iters| run(state, iters));
        });
    }
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = latest_table
);
criterion_main!(benches);
