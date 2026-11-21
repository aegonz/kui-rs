//! The core's allocation row for `cargo perfcheck`: `core/paint_tick`,
//! the paint allocation floor's desk (A26, S7 §7) ticking on a window's
//! phases with no renderer (`kui_core::ab::PaintLoad`, the timing check's
//! `core/paint_tick`): each chart's live chunk re-records, the crosshair
//! moves by its origin row, and the grid and the strip grow within their
//! reserves.
//!
//! The row prints one `[alloc-totals]` record over a fixed sample of frames
//! after a warm-up that covers the growth, so its counts are exact; kui-app's
//! `paint_floor` asserts the same scene allocates nothing. Criterion then
//! times one frame. Wall time is advisory (ADR-001).

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_core::ab::{PaintKind, PaintLoad};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Frames before the sample: past the grid's and the strip's growth.
const WARMUP_FRAMES: u64 = 600;
/// Frames in the allocation sample.
const SAMPLE_FRAMES: u64 = 240;

/// The row's counts over [`SAMPLE_FRAMES`] frames, after the warm-up.
fn sample(load: &mut PaintLoad) -> AllocTotals {
    for k in 0..WARMUP_FRAMES {
        black_box(load.frame(k));
    }
    let start = Snapshot::now();
    for k in WARMUP_FRAMES..WARMUP_FRAMES + SAMPLE_FRAMES {
        black_box(load.frame(k));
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
                let totals = sample(&mut load);
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/paint_tick", &totals)
                );
                empty.insert((load, WARMUP_FRAMES + SAMPLE_FRAMES))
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
