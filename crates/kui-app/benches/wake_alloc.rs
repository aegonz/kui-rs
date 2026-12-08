//! The idle window's wake row for `cargo perfcheck`:
//!
//! - `app/next_wake_paint_pending`: `CoreWindow::next_wake` on an idle
//!   window through the headless harness, with 128 nodes that declare
//!   Paint wakes and one wake pending about an hour out. The loop calls
//!   it each time the window's thread wakes, so a wake costs the idle
//!   window this much each time: the wake's part is one load (the earliest
//!   is kept exact). A linear scan of the entries planted in
//!   `Wakes::earliest` read 83.4 ns a call against 20.6 ns, +305 %, where
//!   A/A runs across rebuilds stayed within 5 %, by hand (2026-12-03);
//!   the timing tool does not run this row.
//!
//! The row prints one `[alloc-totals]` record over a fixed sample of calls
//! after a warm-up, so its counts are exact: perfcheck gates its
//! allocations only. Criterion then times one call; wall time is advisory
//! (ADR-001). Before the warm-up one call must ask for the first frame on
//! the glass at or after the wake asked (`PresentAt(wake)`, F-446: the
//! loop solves it to a start), checked in every profile: any other
//! answer (`Continue`, `Break`, a `WaitUntil`) would time another path.
//! The setup also checks that the loop parks on it: its link stopped and
//! its one deadline the start of the slot that shows the wake, not the
//! slot before or after; and that it stays parked doing nothing: two more
//! refreshes present no frame, build nothing and arm no new deadline. The
//! row builds kui-core with `mutants` (this crate's dev-dependency turns
//! it on for the oracle's tests); no mutant hook is on `next_wake`'s path.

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
/// Refreshes from the settled window's clock to the wake (and half a
/// refresh more): about an hour at 120 Hz.
const AHEAD: u32 = 432_000;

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

/// The idle window and its one wake, pending about an hour out, with the
/// loop parked on it. (The harness settles a window with nothing armed:
/// the wake is asked after.)
fn window() -> (Harness, Instant) {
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
    // Half a refresh after a vsync (the clock reads the last one), so the
    // slot that shows the wake starts inside the refresh before it, and
    // the slots on either side start outside it.
    let period = harness.period();
    let wake = harness.now() + period * AHEAD + period / 2;
    let first = first.expect("a tile");
    harness.edit_body::<Tile, _>(first, LaneBits::from_bits(1 << PAINT), |tile| {
        tile.at = Some(FrameInstant::from_input(wake));
    });
    harness.steps(4);
    assert_eq!(
        harness.core().phases().next_paint_wake(),
        Some(wake),
        "the one wake pending is the one asked"
    );
    // Parked until the wake: no link, and the one deadline the loop armed
    // is the start of the frame that shows it. On the scheduler's slots
    // that is the slot whose target, a refresh after its vsync, is the
    // first at or after the wake: its vsync is half a refresh before the
    // wake and it starts the entry delay after that vsync. The slot before
    // starts more than a refresh before the wake, the slot after past it.
    let armed = harness.armed();
    assert!(
        !harness.link_running() && armed.is_some_and(|at| at + period > wake && at < wake),
        "the loop parks until the wake at {wake:?}: armed {armed:?}"
    );
    // Parked, it works on nothing: two more refreshes, each a stray tick
    // of the stopped link into the parked loop, present no frame, build
    // nothing and make no call on the link (no start, stop, arm or
    // disarm); the link stays stopped and the one deadline stays where it
    // was.
    let calls = harness.link_calls();
    let more = harness.steps(2);
    assert_eq!(
        (more.frames, more.builds),
        (0, 0),
        "parked, the loop presents and builds nothing"
    );
    assert_eq!(
        harness.link_calls(),
        calls,
        "parked, the loop makes no call on its link"
    );
    assert!(
        !harness.link_running() && harness.armed() == armed,
        "parked, the loop keeps its link stopped and its deadline: armed {:?}",
        harness.armed()
    );
    (harness, wake)
}

/// One `next_wake` of the idle window: it asks for the frame that shows
/// its wake.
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
                let (mut harness, wake) = window();
                let now = harness.now();
                let flow = next_wake(&mut harness, now);
                assert_eq!(
                    flow,
                    ControlFlow::PresentAt(wake),
                    "the idle window asks for the frame that shows its wake"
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
