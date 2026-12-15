//! Criterion + `kui-perfcheck` benchmark for `kui-data`: the worker's
//! algorithm ([`kui_data::Engine`]) driven on the bench thread (at its
//! default QoS, unless the row says utility), over a real row table, each
//! step including the order's rebuild and a box's fill, the boxes cycling
//! 4 deep as the inbox cycles them.
//!
//! - `data/resort_100k`, `data/resort_1m`: a sort change (the direction
//!   flips): a full radix sort. 0 allocations once warm.
//! - `data/merge_ticks_300_100k`: 300 ticks on the sorted column at
//!   100,000 rows: a merge. 0 allocations once warm.
//! - `data/burst_3000_1m`, `data/burst_3000_1m_utility`: 3,000 ticks at
//!   1,000,000 rows in one take: one merge, one publication; the second arm
//!   on a thread at the worker's utility QoS. 0 allocations once warm.
//! - `data/load_100k`: a fresh table filled with 100,000 rows (`extend`,
//!   pages of 1,024), taken, sorted and published. Its allocations are the
//!   table's and the engine's growth: recorded, advisory. The UI drain's
//!   time is printed beside it.
//! - `data/query_1m`: a query change at 1,000,000 rows: a re-filter. 0
//!   allocations once warm.
//! - `data/tie_worst_1m`: a sort change on a text column whose 1,000,000
//!   rows share one 8-byte prefix: the tie pass sorts one run of them all.
//!   0 allocations once warm.
//! - `data/take_into`: the UI's apply, without the nudge. The arm with
//!   the nudge, which wakes a parked thread (the apply of a table whose
//!   rows keep changing), is timed and counted beside it. 0 allocations
//!   both ways.
//! - `data/totals_only_1m`: 300 ticks on a totaled column the sort does not
//!   use at 1,000,000 rows: no order copy once the 4 boxes hold the current
//!   order (counted), 0 allocations; a forced copy's time printed beside it.
//!
//! The frames are `kui_data::ab`'s, the timing check's `data/` workloads.
//! Each row is built and counted at its first call, so a run that does not
//! select a row (a filtered one, a listing) builds and reports nothing.

use std::hint::black_box;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_core::cells::{Capacity, Changes, RowTable};
use kui_core::inbox::Budget;
use kui_counters::alloc::{Counting, Snapshot};
use kui_data::ab::{Columns, Load, Rng, Row, TakeInto, VALUE};
use kui_data::{Engine, Go, Publication, Ran, SortSpec};
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Steps before and in the allocation sample, at 100,000 rows and less.
const WARMUP_ITERS: u64 = 32;
const SAMPLE_ITERS: u64 = 120;
/// The same at 1,000,000 rows, whose steps take milliseconds.
const WARMUP_ITERS_1M: u64 = 8;
const SAMPLE_ITERS_1M: u64 = 24;

/// Run `step` `warmup` times, then count the allocations of `sample` more
/// on this thread.
fn sample_allocs(warmup: u64, sample: u64, mut step: impl FnMut()) -> AllocTotals {
    for _ in 0..warmup {
        step();
    }
    let start = Snapshot::now();
    for _ in 0..sample {
        step();
    }
    let counts = Snapshot::now().since(start).region(0);
    AllocTotals {
        iters: sample,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

fn report(name: &str, totals: &AllocTotals, exact: bool) {
    if exact {
        assert_eq!(totals.allocs, 0, "{name} must allocate 0: {totals:?}");
    }
    eprintln!(
        "{}",
        kui_perf_schema::format_alloc_totals_line(name, totals)
    );
}

/// A load's frame: its writes untimed, its step timed.
fn timed(load: &mut Load, iters: u64) -> Duration {
    let mut total = Duration::ZERO;
    for _ in 0..iters {
        load.prepare();
        let start = Instant::now();
        black_box(load.step());
        total += start.elapsed();
    }
    total
}

/// The rows that time a [`Load`] on the bench thread.
fn load_rows(c: &mut Criterion) {
    let mut group = c.benchmark_group("data");
    for (id, big) in [
        ("resort_100k", false),
        ("resort_1m", true),
        ("merge_ticks_300_100k", false),
        ("burst_3000_1m", true),
        ("query_1m", true),
        ("tie_worst_1m", true),
    ] {
        let name = format!("data/{id}");
        let mut held: Option<Load> = None;
        group.bench_function(id, move |b| {
            let load = held.get_or_insert_with(|| {
                let mut load = Load::new(&name).expect("a data workload");
                let (warmup, sample) = if big {
                    (WARMUP_ITERS_1M, SAMPLE_ITERS_1M)
                } else {
                    (WARMUP_ITERS, SAMPLE_ITERS)
                };
                let totals = sample_allocs(warmup, sample, || {
                    load.prepare();
                    black_box(load.step());
                });
                report(&name, &totals, true);
                load
            });
            b.iter_custom(|iters| timed(load, iters));
        });
    }
    group.finish();
}

/// `data/burst_3000_1m_utility`: the burst on a thread at the worker's
/// utility QoS, as the worker runs it.
fn burst_utility(c: &mut Criterion) {
    const NAME: &str = "data/burst_3000_1m_utility";
    let (ask, asked) = mpsc::channel::<u64>();
    let (answer, answered) = mpsc::channel::<Duration>();
    let thread = std::thread::spawn(move || {
        let set = kui_data::testing::set_utility_qos();
        // Made, and counted, at the first ask: a run that does not select
        // the row builds and reports nothing.
        let mut held: Option<Load> = None;
        while let Ok(iters) = asked.recv() {
            let load = held.get_or_insert_with(|| {
                let mut load = Load::new("data/burst_3000_1m").expect("a data workload");
                let totals = sample_allocs(WARMUP_ITERS_1M, SAMPLE_ITERS_1M, || {
                    load.prepare();
                    black_box(load.step());
                });
                report(NAME, &totals, true);
                eprintln!("{NAME}: utility QoS set: {set}");
                load
            });
            if answer.send(timed(load, iters)).is_err() {
                break;
            }
        }
    });
    let mut group = c.benchmark_group("data");
    group.bench_function("burst_3000_1m_utility", |b| {
        b.iter_custom(|iters| {
            ask.send(iters).expect("the utility thread runs");
            answered.recv().expect("the utility thread answers")
        });
    });
    group.finish();
    drop(ask);
    thread.join().expect("the utility thread");
}

/// `data/totals_only_1m`: no order copy once warm; a forced copy's time
/// printed beside it.
fn totals_only(c: &mut Criterion) {
    const NAME: &str = "data/totals_only_1m";
    let mut held: Option<Load> = None;
    let mut group = c.benchmark_group("data");
    group.bench_function("totals_only_1m", |b| {
        let load = held.get_or_insert_with(|| {
            let mut load = Load::new(NAME).expect("a data workload");
            for _ in 0..WARMUP_ITERS_1M {
                load.prepare();
                load.step();
            }
            let copies = load.rig.engine.stats().order_copies;
            let totals = sample_allocs(0, SAMPLE_ITERS_1M, || {
                load.prepare();
                black_box(load.step());
            });
            report(NAME, &totals, true);
            assert_eq!(
                load.rig.engine.stats().order_copies,
                copies,
                "{NAME}: no order copy once the boxes hold the order"
            );
            let normal = timed(&mut load, SAMPLE_ITERS_1M);
            // Beside it: the same ticks with every fill copying the order.
            let mut forced = Duration::ZERO;
            for _ in 0..SAMPLE_ITERS_1M {
                load.prepare();
                load.rig.forget_boxes();
                let start = Instant::now();
                black_box(load.step());
                forced += start.elapsed();
            }
            eprintln!(
                "{NAME}: {} ns a publication, {} ns with a forced order copy",
                normal.as_nanos() / u128::from(SAMPLE_ITERS_1M),
                forced.as_nanos() / u128::from(SAMPLE_ITERS_1M),
            );
            load.rig.warm();
            load
        });
        b.iter_custom(|iters| timed(load, iters));
    });
    group.finish();
}

/// `data/load_100k`: a fresh table and engine, 100,000 rows.
fn load_100k(c: &mut Criterion) {
    const NAME: &str = "data/load_100k";
    const N: u32 = 100_000;
    let mut rng = Rng::new(0x10AD);
    let rows: Vec<Row> = (0..N).map(|_| rng.row()).collect();
    let mut keys = Vec::with_capacity(N as usize);
    let mut shown = Box::<Publication>::default();
    let mut load = |drain: &mut Duration| {
        let changes = Changes::new(64, || {});
        let mut table = RowTable::new(&changes, Capacity::new(N, N), 64);
        keys.clear();
        table
            .tx
            .extend(&rows, &mut keys)
            .expect("room for the rows");
        let mut engine = Engine::new(Columns);
        engine.set_sort(SortSpec::asc(VALUE));
        engine.take(&mut table.worker);
        while engine.run(&mut |_| Go::On) == Ran::Restart {}
        engine.fill(&mut shown, 1);
        let start = Instant::now();
        black_box(table.feed.drain(Budget::UNLIMITED, |_, _| {}));
        *drain += start.elapsed();
        black_box(shown.count());
    };
    let mut counted = false;
    let mut group = c.benchmark_group("data");
    group.bench_function("load_100k", |b| {
        // Counted at the first call: a run that does not select the row
        // reports nothing.
        if !counted {
            counted = true;
            let mut drain = Duration::ZERO;
            let totals = sample_allocs(2, 8, || load(&mut drain));
            report(NAME, &totals, false);
            eprintln!("{NAME}: UI drain {} ns", drain.as_nanos() / 10);
        }
        b.iter(|| {
            let mut ignored = Duration::ZERO;
            load(&mut ignored);
        });
    });
    group.finish();
}

/// `data/take_into`'s name.
const TAKE_INTO: &str = "data/take_into";

/// `data/take_into`: the UI's apply, without and with the nudge.
fn take_into(c: &mut Criterion) {
    let mut held: Option<TakeInto> = None;
    let mut group = c.benchmark_group("data");
    group.bench_function("take_into", |b| {
        // Made, and counted, at the first call: a run that does not select
        // the row builds and reports nothing.
        let quiet = held.get_or_insert_with(|| {
            let mut quiet = TakeInto::new(false);
            let totals = sample_allocs(WARMUP_ITERS, SAMPLE_ITERS * 100, || quiet.step());
            report(TAKE_INTO, &totals, true);
            nudged_beside();
            quiet
        });
        b.iter(|| quiet.step());
    });
    group.finish();
}

/// `data/take_into`'s arm with the nudge: counted and timed beside the row.
fn nudged_beside() {
    const NAME: &str = TAKE_INTO;
    let mut nudged = TakeInto::new(true);
    let totals = sample_allocs(WARMUP_ITERS, SAMPLE_ITERS, || {
        nudged.prepare();
        nudged.step();
    });
    assert_eq!(
        totals.allocs, 0,
        "{NAME} with the nudge must allocate 0: {totals:?}"
    );
    let before = nudged.nudges();
    let mut applies: Vec<Duration> = (0..2_000)
        .map(|_| {
            nudged.prepare();
            let start = Instant::now();
            nudged.step();
            start.elapsed()
        })
        .collect();
    assert_eq!(nudged.nudges() - before, 2_000, "every apply nudged");
    applies.sort_unstable();
    eprintln!(
        "{NAME}: {} ns an apply that wakes the worker (median; the 99th of 100: {} ns)",
        applies[applies.len() / 2].as_nanos(),
        applies[applies.len() * 99 / 100].as_nanos(),
    );
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = load_rows, burst_utility, totals_only, load_100k, take_into
);
criterion_main!(benches);
