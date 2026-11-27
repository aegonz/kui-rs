//! The widgets' motion rows for `cargo perfcheck`, each on a window's phases
//! with no renderer:
//!
//! - `widgets/release_burst_1k`: 1,000 keys releasing in one ingest
//!   (`kui_widgets::ab::ReleaseBurstLoad`, WFX1a council item 1): each frame
//!   retargets every key's press ease, which replaces a live shot stamped
//!   with the same start as the other 999 (review S1), then stamps and runs
//!   all of them;
//! - `widgets/feel_ambient_switch_2k`: a scope of 2,000 keys whose feel
//!   switches each frame between one with no ambient effect and one that
//!   drifts its 50 Primary keys (`kui_widgets::ab::FeelAmbientSwitchLoad`,
//!   WFX2 review B1): each switch asks one full `Props` pass, and the
//!   drifts start or retire.
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample of frames
//! after a warm-up, so its counts are exact. Criterion then times one frame.
//! Wall time is advisory (ADR-001).

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_widgets::ab::{FeelAmbientSwitchLoad, ReleaseBurstLoad};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Frames before the sample: past the staged records' growth.
const WARMUP_FRAMES: u64 = 16;
/// Frames in the allocation sample.
const SAMPLE_FRAMES: u64 = 64;

/// The row's counts over [`SAMPLE_FRAMES`] frames of `frame`, after the
/// warm-up.
fn sample(mut frame: impl FnMut() -> u64) -> AllocTotals {
    for _ in 0..WARMUP_FRAMES {
        black_box(frame());
    }
    let start = Snapshot::now();
    for _ in 0..SAMPLE_FRAMES {
        black_box(frame());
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
                let totals = sample(|| load.frame());
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("widgets/release_burst_1k", &totals)
                );
                empty.insert(load)
            }
        };
        b.iter(|| black_box(load.frame()));
    });
    let mut switch: Option<FeelAmbientSwitchLoad> = None;
    group.bench_function("feel_ambient_switch_2k", move |b| {
        let load = match &mut switch {
            Some(load) => load,
            empty => {
                let mut load = FeelAmbientSwitchLoad::new();
                let totals = sample(|| load.frame());
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(
                        "widgets/feel_ambient_switch_2k",
                        &totals
                    )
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
