//! The widgets' rebind rows for `cargo perfcheck`: `widgets/rebind_1k_buttons`,
//! 1,000 labelled buttons with actions whose parent's view re-runs each frame
//! and rebinds every one with equal props (`kui_widgets::ab::RebindLoad`),
//! and its control, `widgets/rebind_1k_buttons_one_changed`, where one
//! button's finish alternates so its node repaints.
//!
//! The equal row is the compare path that a change to widget props, actions
//! or the builder reshapes. All 1,000 labels are one shared `&'static str`,
//! so each label compare returns on its pointer; the rows do not time a byte
//! compare of distinct labels. Each frame asserts its own counts (the view ran,
//! every node was compared, only the changed button ran a lane), so a row
//! that did less stops instead of reading as faster.
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample of frames
//! after a warm-up, so its counts are exact; kui-widgets'
//! `tests/allocations.rs` asserts the same frames allocate nothing.
//! Criterion then times one frame. Wall time is advisory (ADR-001).

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_widgets::ab::{FeelSwitchPartsLoad, RebindLoad, RebindStep};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Frames before the sample.
const WARMUP_FRAMES: u64 = 64;
/// Frames in the allocation sample.
const SAMPLE_FRAMES: u64 = 240;

/// The row's counts over [`SAMPLE_FRAMES`] frames, after the warm-up.
fn sample(load: &mut RebindLoad) -> AllocTotals {
    for _ in 0..WARMUP_FRAMES {
        black_box(load.frame());
    }
    let start = Snapshot::now();
    for _ in 0..SAMPLE_FRAMES {
        black_box(load.frame());
    }
    let counts = Snapshot::now().since(start).region(0);
    AllocTotals {
        iters: SAMPLE_FRAMES,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

/// One row: the load is made on the first call, so listing the rows builds
/// nothing.
fn row(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    name: &str,
    step: RebindStep,
) {
    let id = format!("widgets/{name}");
    let mut load: Option<RebindLoad> = None;
    group.bench_function(name, move |b| {
        let load = match &mut load {
            Some(load) => load,
            empty => {
                let fonts = Arc::new(kui_text::testing::plex_sans());
                let mut load = RebindLoad::with_theme(step, fonts, kui_theme_rubber::THEME);
                let totals = sample(&mut load);
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&id, &totals)
                );
                empty.insert(load)
            }
        };
        b.iter(|| black_box(load.frame()));
    });
}

fn widgets_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("widgets");
    row(&mut group, "rebind_1k_buttons", RebindStep::Equal);
    row(
        &mut group,
        "rebind_1k_buttons_one_changed",
        RebindStep::OneChanged,
    );
    let mut parts: Option<FeelSwitchPartsLoad> = None;
    group.bench_function("feel_switch_parts", move |b| {
        let load = match &mut parts {
            Some(load) => load,
            empty => {
                let mut load = FeelSwitchPartsLoad::new();
                for _ in 0..WARMUP_FRAMES {
                    black_box(load.frame());
                }
                let start = Snapshot::now();
                for _ in 0..SAMPLE_FRAMES {
                    black_box(load.frame());
                }
                let counts = Snapshot::now().since(start).region(0);
                let totals = AllocTotals {
                    iters: SAMPLE_FRAMES,
                    allocs: counts.allocs,
                    deallocs: counts.deallocs,
                    alloc_bytes: counts.alloc_bytes,
                    dealloc_bytes: counts.dealloc_bytes,
                };
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("widgets/feel_switch_parts", &totals)
                );
                empty.insert(load)
            }
        };
        b.iter(|| black_box(load.frame()));
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = widgets_alloc
);
criterion_main!(benches);
