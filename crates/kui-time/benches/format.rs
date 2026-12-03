//! The clock's row for `cargo perfcheck`:
//!
//! - `time/format`: one clock read, as a clock's Paint makes it: a UTC
//!   instant's New York offset from the [`OffsetCache`] (inside its span,
//!   so Jiff does not run) and its local time written `HH:MM:SS.mmm` into a
//!   `[u8; 16]`. The instants step a millisecond at a time through one
//!   summer afternoon.
//!
//! It prints one `[alloc-totals]` record over a fixed sample of reads after
//! a warm-up, so its counts are exact; the gate holds them (MT-8's exit:
//! none). Wall time is advisory (ADR-001), reviewed against an A/A band.

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_time::{OffsetCache, TIME_BYTES, TimeFmt, Zone};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const NS: i64 = 1_000_000_000;
/// 2026-07-15T18:00:00Z: an afternoon inside New York's summer span.
const AFTERNOON: i64 = 1_784_138_400 * NS;
/// Reads before the allocation sample.
const WARMUP: u64 = 4_096;
/// Reads in the allocation sample.
const SAMPLE: u64 = 65_536;

/// A clock: its zone's cache, its buffer and the instant it shows.
struct Clock {
    zone: OffsetCache,
    out: [u8; TIME_BYTES],
    at: i64,
}

impl Clock {
    fn new() -> Self {
        kui_time::prewarm();
        let mut zone = OffsetCache::new(Zone::NewYork);
        let _ = zone.offset_at(AFTERNOON);
        Self {
            zone,
            out: [0; TIME_BYTES],
            at: AFTERNOON,
        }
    }

    /// One read: the next millisecond's local time, written.
    #[inline]
    fn read(&mut self) -> usize {
        self.at += 1_000_000;
        let local = self.zone.local_ns(black_box(self.at));
        let len = TimeFmt::COLUMN.write(local, &mut self.out).0;
        // The bytes are read: the write cannot be dropped.
        black_box(&self.out);
        len
    }

    /// The counts of [`SAMPLE`] reads after [`WARMUP`]; every read stays in
    /// the span it started in, so none ran Jiff.
    fn sample(&mut self) -> AllocTotals {
        for _ in 0..WARMUP {
            black_box(self.read());
        }
        let lookups = self.zone.lookups();
        let start = Snapshot::now();
        for _ in 0..SAMPLE {
            black_box(self.read());
        }
        let counts = Snapshot::now().since(start).region(0);
        assert_eq!(self.zone.lookups(), lookups, "time/format left its span");
        self.at = AFTERNOON;
        AllocTotals {
            iters: SAMPLE,
            allocs: counts.allocs,
            deallocs: counts.deallocs,
            alloc_bytes: counts.alloc_bytes,
            dealloc_bytes: counts.dealloc_bytes,
        }
    }
}

fn time(c: &mut Criterion) {
    let mut group = c.benchmark_group("time");
    // Made on the first call: listing the row builds nothing.
    let mut clock: Option<Clock> = None;
    group.bench_function("format", move |b| {
        let clock = clock.get_or_insert_with(|| {
            let mut clock = Clock::new();
            let totals = clock.sample();
            eprintln!(
                "{}",
                kui_perf_schema::format_alloc_totals_line("time/format", &totals)
            );
            clock
        });
        b.iter(|| {
            // An hour of milliseconds, then back: the span holds them all.
            if clock.at > AFTERNOON + 3_600 * NS {
                clock.at = AFTERNOON;
            }
            black_box(clock.read())
        });
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = time
);
criterion_main!(benches);
