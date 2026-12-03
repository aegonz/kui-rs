//! The idle window's wake row for `cargo perfcheck`:
//!
//! - `app/next_wake_paint_pending`: `CoreWindow::next_wake` on an idle
//!   window through the headless harness, with 128 nodes that declare
//!   Paint wakes and one wake pending an hour out. The loop calls it each
//!   time the window's thread wakes, so a wake costs the idle window this
//!   much each time: the wake's part is one load (the earliest is kept
//!   exact). A linear scan of the entries planted in `Wakes::earliest`
//!   read 83.4 ns a call against 20.6 ns, +305 %, where A/A runs across
//!   rebuilds stayed within 5 %, by hand (the KUI orchestrator's
//!   `claude-review/mt7a-ultra/evidence/`, 2026-12-03); the timing tool
//!   does not run this row.
//!
//! The row prints one `[alloc-totals]` record over a fixed sample of calls
//! after a warm-up, so its counts are exact: perfcheck gates its
//! allocations only. Criterion then times one call; wall time is advisory
//! (ADR-001). Before the warm-up one call must park until the wake
//! (`WaitUntil`), checked in every profile: an early return would time a
//! cheaper path. The row builds kui-core with `mutants` (this crate's
//! dev-dependency turns it on for the oracle's tests); no mutant hook is
//! on `next_wake`'s path.

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_app::testing::{Env, Harness};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, PAINT, PaintCx, Rd, lane};
use kui_core::slots::At;
use kui_core::time::FrameInstant;
use kui_counters::alloc::{Counting, Snapshot};
use kui_frame::ControlFlow;
use kui_host::app::window_loop::UiCore;
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Nodes that declare Paint wakes.
const NODES: usize = 128;
/// Calls before the sample.
const WARMUP: u64 = 60;
/// Calls in the allocation sample.
const SAMPLE: u64 = 240;

/// A tile; the first asks to paint again at `at` until a frame samples it.
struct Tile {
    at: Option<FrameInstant>,
}

impl Body for Tile {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if let Some(at) = self.at {
            cx.repaint_at(at);
        }
        cx.fill_rect([0.0, 0.0, 8.0, 8.0], kui_records::Paint::slot(1));
    }
}

struct Root;

impl Body for Root {}

/// The idle window, its one wake pending an hour out. (The harness
/// settles a window with nothing armed: the wake is asked after.)
fn window() -> Harness {
    let mut first = None;
    let mut harness = Harness::with_root(Env::PANEL, Config::default(), |cx| {
        let root = cx.root();
        let spec = MountSpec {
            flags: NodeFlags::WAKES,
            ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        };
        for _ in 0..NODES {
            let node = cx
                .mount(Some(root), At::End, spec, Tile { at: None })
                .expect("the tiles fit the window");
            first.get_or_insert(node);
        }
        Root
    });
    let wake = FrameInstant::from_input(harness.now() + Duration::from_hours(1));
    let first = first.expect("a tile");
    harness.edit_body::<Tile, _>(first, LaneBits::from_bits(1 << PAINT), |tile| {
        tile.at = Some(wake);
    });
    harness.steps(4);
    assert!(
        harness.core().phases().next_paint_wake().is_some(),
        "one wake pending"
    );
    harness
}

/// One `next_wake` of the idle window: it parks until its wake.
fn next_wake(harness: &mut Harness, now: Instant) -> ControlFlow {
    UiCore::<()>::next_wake(harness.core_mut(), now)
}

fn wake_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("app");
    // Made on the first call: listing the row builds nothing.
    let mut idle: Option<(Harness, Instant)> = None;
    group.bench_function("next_wake_paint_pending", move |b| {
        let (harness, now) = match &mut idle {
            Some(idle) => idle,
            empty => {
                let mut harness = window();
                let now = harness.now();
                let flow = next_wake(&mut harness, now);
                assert!(
                    matches!(flow, ControlFlow::WaitUntil(_)),
                    "the idle window parks until its wake: {flow:?}"
                );
                for _ in 0..WARMUP {
                    black_box(next_wake(&mut harness, now));
                }
                let start = Snapshot::now();
                for _ in 0..SAMPLE {
                    black_box(next_wake(&mut harness, now));
                }
                let counts = Snapshot::now().since(start).region(0);
                let totals = AllocTotals {
                    iters: SAMPLE,
                    allocs: counts.allocs,
                    deallocs: counts.deallocs,
                    alloc_bytes: counts.alloc_bytes,
                    dealloc_bytes: counts.dealloc_bytes,
                };
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(
                        "app/next_wake_paint_pending",
                        &totals
                    )
                );
                empty.insert((harness, now))
            }
        };
        let now = *now;
        b.iter(|| black_box(next_wake(harness, now)));
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = wake_alloc
);
criterion_main!(benches);
