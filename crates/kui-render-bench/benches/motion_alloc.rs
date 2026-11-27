//! The widgets' motion row for `cargo perfcheck`: `widgets/release_burst_1k`,
//! 1,000 keys releasing in one ingest on a window's phases with no renderer
//! (`kui_widgets::ab::ReleaseBurstLoad`, WFX1a council item 1): each frame
//! retargets every key's press ease, which replaces a live shot stamped with
//! the same start as the other 999 (review S1), then stamps and runs all of
//! them.
//!
//! The row prints one `[alloc-totals]` record over a fixed sample of frames
//! after a warm-up, so its counts are exact. Criterion then times one frame.
//! Wall time is advisory (ADR-001).

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_widgets::ab::ReleaseBurstLoad;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Frames before the sample: past the staged records' growth.
const WARMUP_FRAMES: u64 = 16;
/// Frames in the allocation sample.
const SAMPLE_FRAMES: u64 = 64;

/// The row's counts over [`SAMPLE_FRAMES`] frames, after the warm-up.
fn sample(load: &mut ReleaseBurstLoad) -> AllocTotals {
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

fn motion_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("widgets");
    // Made on the first call: listing the row builds nothing.
    let mut load: Option<ReleaseBurstLoad> = None;
    group.bench_function("release_burst_1k", move |b| {
        let load = match &mut load {
            Some(load) => load,
            empty => {
                let mut load = ReleaseBurstLoad::new();
                let totals = sample(&mut load);
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("widgets/release_burst_1k", &totals)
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
    targets = motion_alloc
);
criterion_main!(benches);
