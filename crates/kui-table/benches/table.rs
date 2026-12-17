//! Criterion + `kui-perfcheck` benchmark for `kui-table` (MT-D3 §3.10):
//!
//! - `table/tick_256x50`: 256 applies (`Local::edit_if` on a 128-byte product
//!   row), 50 changed visible rows across 8 fixed numeric columns. Asserts
//!   strictly `B == 0`, `M == 0`, `P == 0`, `Props == 0`, `Paint == 50`,
//!   `segments == 50`, and exact `0` heap allocations after warm-up.
//! - `table/tick_256x50_actions`: the same tick with three row actions,
//!   whose labels each slot draws flat.
//! - `table/tick_256x50_alerts`: the same tick built with `.alerts(true)`,
//!   one in five shown rows alerting.
//! - `table/arrow`: one `select` + reveal of the next key on a 64-slot
//!   table, 10 rows shown, then the frame. Asserts `B == 0`, `M == 0`,
//!   `P == 0`, Props exactly when the reveal scrolls, `Paint == 1` and one
//!   segment (the selection node's), and exact `0` heap allocations after
//!   warm-up.
//! - `table/select_range_100k`: a Shift-click on a multi-select fed table
//!   over 100,000 rows that selects every row from the first to it, then
//!   the frame. Asserts no Build, Measure, Place or Props, no node painted
//!   but Rows and the selection and hover nodes (never a slot), and
//!   exact `0` heap allocations after warm-up (the set is allocated at
//!   setup). Its wall time is advisory.
//!
//! The ticks are `kui_table::ab::TickLoad`'s arms and the arrow is
//! `kui_table::ab::ArrowLoad`, the timing check's `table/` frames; the
//! Shift-click is `kui_table::ab::FedSelectLoad`, a perfcheck row only.
//! All run under Soft Rubber.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_table::ab::{Arm, ArrowLoad, FedSelectLoad, TickLoad};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const WARMUP_ITERS: u64 = 32;
const SAMPLE_ITERS: u64 = 120;

fn sample_allocs(mut step: impl FnMut() -> u64) -> AllocTotals {
    for _ in 0..WARMUP_ITERS {
        black_box(step());
    }
    let start = Snapshot::now();
    for _ in 0..SAMPLE_ITERS {
        black_box(step());
    }
    let counts = Snapshot::now().since(start).region(0);
    AllocTotals {
        iters: SAMPLE_ITERS,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

fn table_benches(c: &mut Criterion) {
    let mut group = c.benchmark_group("table");
    for (id, arm) in [
        ("tick_256x50", Arm::Plain),
        ("tick_256x50_actions", Arm::Actions),
        ("tick_256x50_alerts", Arm::Alerts),
    ] {
        let mut bench: Option<TickLoad> = None;
        group.bench_function(id, move |b| {
            let load = bench.get_or_insert_with(|| {
                let mut load = TickLoad::with_arm(
                    &kui_theme_rubber::THEME,
                    Arc::new(kui_text::testing::plex_sans_with(
                        kui_theme_rubber::RUBBER_GLYPHS.sets(),
                    )),
                    arm,
                );
                let name = format!("table/{id}");
                let totals = sample_allocs(|| load.step());
                assert_eq!(totals.allocs, 0, "{name} must allocate 0: {totals:?}");
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&name, &totals)
                );
                load
            });
            b.iter(|| black_box(load.step()));
        });
    }
    let mut arrow: Option<ArrowLoad> = None;
    group.bench_function("arrow", move |b| {
        let load = arrow.get_or_insert_with(|| {
            let mut load = ArrowLoad::new(
                &kui_theme_rubber::THEME,
                Arc::new(kui_text::testing::plex_sans_with(
                    kui_theme_rubber::RUBBER_GLYPHS.sets(),
                )),
            );
            let totals = sample_allocs(|| load.step());
            assert_eq!(totals.allocs, 0, "table/arrow must allocate 0: {totals:?}");
            eprintln!(
                "{}",
                kui_perf_schema::format_alloc_totals_line("table/arrow", &totals)
            );
            load
        });
        b.iter(|| black_box(load.step()));
    });
    let mut range: Option<FedSelectLoad> = None;
    group.bench_function("select_range_100k", move |b| {
        let load = range.get_or_insert_with(|| {
            // The theme's icons draw from its sets: the library has them.
            let fonts = kui_text::FontLibrary::builder()
                .system_fonts(kui_text::SystemFonts::None)
                .font_data(kui_text::testing::PLEX_SANS)
                .default_family(kui_text::testing::PLEX_SANS_FAMILY)
                .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
                .build();
            let mut load = FedSelectLoad::new(&kui_theme_rubber::THEME, Arc::new(fonts));
            let totals = sample_allocs(|| load.step());
            load.assert_shown();
            assert_eq!(
                totals.allocs, 0,
                "table/select_range_100k must allocate 0: {totals:?}"
            );
            eprintln!(
                "{}",
                kui_perf_schema::format_alloc_totals_line("table/select_range_100k", &totals)
            );
            load
        });
        b.iter(|| black_box(load.step()));
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = table_benches
);
criterion_main!(benches);
