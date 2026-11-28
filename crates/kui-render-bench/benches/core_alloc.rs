//! The core's allocation rows for `cargo perfcheck`:
//!
//! - `core/paint_tick`, the paint allocation floor's desk ticking on a
//!   window's phases with no renderer (`kui_core::ab::PaintLoad`, the
//!   timing check's `core/paint_tick`): each chart's live chunk
//!   re-records, the crosshair moves by its origin row, and the grid and
//!   the strip grow within their reserves. kui-app's `paint_floor` asserts
//!   the same scene allocates nothing.
//! - `core/layout_text_resize_cut_1k`, the timing check's row of the same
//!   name (`kui_core::ab::TextLoad::resize_cut`): 1,000 labels in a column
//!   whose width grows a device pixel a frame, the ten notes on one line
//!   and cut with an ellipsis at each new width. What a resize costs a
//!   label that overflows: each cut is a new shape, so it allocates, and
//!   the row holds how much.
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample of
//! frames after a warm-up (past the desk's growth; past the text window's
//! first shapes), so its counts are exact. Criterion then times one frame.
//! Wall time is advisory (ADR-001).

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_core::ab::{PaintKind, PaintLoad, TextLoad};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// The desk's frames before its sample: past the grid's and the strip's
/// growth.
const PAINT_WARMUP: u64 = 600;
/// The text window's frames before its sample, as the timing check's.
const TEXT_WARMUP: u64 = 60;
/// Frames in each allocation sample.
const SAMPLE_FRAMES: u64 = 240;

/// The counts of `frame` over [`SAMPLE_FRAMES`] frames, after `warmup`.
fn sample(warmup: u64, mut frame: impl FnMut(u64)) -> AllocTotals {
    for k in 0..warmup {
        frame(k);
    }
    let start = Snapshot::now();
    for k in warmup..warmup + SAMPLE_FRAMES {
        frame(k);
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

fn core_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("core");
    // Made on the first call: listing the row builds nothing.
    let mut load: Option<(PaintLoad, u64)> = None;
    group.bench_function("paint_tick", move |b| {
        let (load, k) = match &mut load {
            Some(load) => load,
            empty => {
                let mut load = PaintLoad::new(PaintKind::Tick);
                let totals = sample(PAINT_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/paint_tick", &totals)
                );
                empty.insert((load, PAINT_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
    let mut text: Option<(TextLoad, u64)> = None;
    group.bench_function("layout_text_resize_cut_1k", move |b| {
        let (load, k) = match &mut text {
            Some(load) => load,
            empty => {
                let mut load = TextLoad::resize_cut(Arc::new(kui_text::testing::plex_sans()));
                let totals = sample(TEXT_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(
                        "core/layout_text_resize_cut_1k",
                        &totals
                    )
                );
                empty.insert((load, TEXT_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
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
    targets = core_alloc
);
criterion_main!(benches);
