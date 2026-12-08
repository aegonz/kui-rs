//! The paced window's parked loop row for `cargo perfcheck`:
//!
//! - `app/parked_iteration_paced`: whole iterations of a paced window's
//!   loop while it is parked on its one wake, on the built-in panel
//!   (adaptive, 120 Hz, glass depth 2), through the headless harness, with
//!   128 nodes that declare Paint wakes and the one wake pending about 30
//!   days out (no timed run of millions of refreshes reaches it). Each
//!   iteration is one refresh: a stray tick of the stopped link runs the
//!   loop where a window's thread would wait (as `host/paced_idle` does on
//!   the host's stub core). The loop finds no wake bit and no reading,
//!   asks the core for its next wake (the frame that shows it,
//!   `PresentAt(wake)`, F-446), solves that frame's start twice (the
//!   park's and the link's) and parks on the same deadline. kui-host's
//!   window loop doc claims those solves take no lock, no allocation and
//!   no clock read. The row gates the allocations and the reads of the
//!   loop's own clock; locks it does not count (it sees no link call: no
//!   deadline is armed).
//!
//! The row prints one `[alloc-totals]` record over a fixed sample of
//! iterations after a warm-up, so its counts are exact: perfcheck gates
//! its allocations. Over the same sample the setup checks, in every
//! profile, that the loop read its clock once an iteration (its own
//! `now`; the solves read none), presented and built nothing, armed no
//! deadline, and kept its link stopped and its one deadline. Before the
//! warm-up one call must ask for the frame that shows the wake and the
//! loop must park on that frame's start, so no other path is timed. The
//! harness counts clock reads only with `metrics`, so the row needs it
//! (perfcheck turns it on). Criterion then times one iteration with its
//! driving, and after each timed batch the setup checks the loop is still
//! parked on the same deadline (a timed run that reached the wake would
//! time another path); wall time is advisory (ADR-001).

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_app::testing::{Env, Harness, Step};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, PAINT, PaintCx, Rd, lane};
use kui_core::slots::At;
use kui_core::time::FrameInstant;
use kui_counters::alloc::{Counting, Snapshot};
use kui_frame::{ControlFlow, RefreshKind};
use kui_host::app::window_loop::UiCore;
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Nodes that declare Paint wakes.
const NODES: usize = 128;
/// Iterations before the sample.
const WARMUP: u32 = 60;
/// Iterations in the sample.
const SAMPLE: u32 = 240;
/// Refreshes from the settled window's clock to the wake (and half a
/// refresh more): about 30 days at 120 Hz.
const AHEAD: u32 = 311_040_000;
/// Each frame's GPU time (the window's startup frames only).
const GPU: Duration = Duration::from_millis(1);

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

/// The paced idle window and its one wake, pending about 30 days out,
/// with the loop parked on the start of the frame that shows it.
fn window() -> Harness {
    let mut first = None;
    let env = Env::PANEL.paced(RefreshKind::Adaptive, GPU, 2);
    let mut harness = Harness::with_root(env, Config::default(), |cx| {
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
    let now = harness.now();
    assert_eq!(
        UiCore::<()>::next_wake(harness.core_mut(), now),
        ControlFlow::PresentAt(wake),
        "the idle window asks for the frame that shows its wake"
    );
    // Parked until the start of the frame that shows the wake: no link,
    // and one deadline, before the wake by less than the frame's lead (a
    // few refreshes on the panel).
    let armed = harness.armed();
    assert!(
        !harness.link_running() && armed.is_some_and(|at| at < wake && wake - at < period * 8),
        "the loop parks until the start of the wake's frame at {wake:?}: armed {armed:?}"
    );
    harness
}

/// `iterations` refreshes of the parked loop, each one whole iteration,
/// checked: one clock read each, no frame, no build, no deadline armed,
/// the link stopped and the deadline kept. Returns the allocations.
fn parked(harness: &mut Harness, iterations: u32) -> Snapshot {
    let armed = harness.armed();
    let (arms, reads) = (harness.arms(), harness.clock_reads());
    let start = Snapshot::now();
    let mut steps = Step::default();
    for _ in 0..iterations {
        steps.add(black_box(harness.step()));
    }
    let allocs = Snapshot::now().since(start);
    assert_eq!(
        harness.clock_reads() - reads,
        u64::from(iterations),
        "one clock read an iteration, the loop's own: the solves read none"
    );
    assert_eq!(
        (steps.frames, steps.builds),
        (0, 0),
        "parked, the loop presents and builds nothing"
    );
    assert_eq!(harness.arms(), arms, "parked, the loop arms no deadline");
    assert!(
        !harness.link_running() && harness.armed() == armed,
        "parked, the loop keeps its link stopped and its deadline: armed {:?}",
        harness.armed()
    );
    allocs
}

fn parked_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("app");
    // Made on the first call: listing the row builds nothing.
    let mut idle: Option<(Harness, Option<Instant>)> = None;
    group.bench_function("parked_iteration_paced", move |b| {
        let (harness, armed) = match &mut idle {
            Some(idle) => idle,
            empty => {
                let mut harness = window();
                let armed = harness.armed();
                parked(&mut harness, WARMUP);
                let counts = parked(&mut harness, SAMPLE).region(0);
                let totals = AllocTotals {
                    iters: u64::from(SAMPLE),
                    allocs: counts.allocs,
                    deallocs: counts.deallocs,
                    alloc_bytes: counts.alloc_bytes,
                    dealloc_bytes: counts.dealloc_bytes,
                };
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(
                        "app/parked_iteration_paced",
                        &totals
                    )
                );
                empty.insert((harness, armed))
            }
        };
        b.iter(|| black_box(harness.step()));
        assert!(
            !harness.link_running() && harness.armed() == *armed,
            "the timed run stays parked on its deadline {armed:?}: armed {:?}",
            harness.armed()
        );
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = parked_alloc
);
criterion_main!(benches);
