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
//!   `PresentAt(wake)`, F-446), solves that frame's start once (the
//!   park's; the link takes from it that no frame is due, F-721) and
//!   parks on the same deadline. kui-host's window loop doc claims that
//!   solve takes no lock, no allocation and no clock read. The row gates
//!   the allocations, the reads of the loop's own clock and its calls on
//!   its link (on a window each is a message to the link thread, under
//!   that thread's lock): none.
//!
//! The row prints one `[alloc-totals]` record over a fixed sample of
//! iterations after a warm-up, so its counts are exact: perfcheck gates
//! its allocations. Over the same sample the setup checks, in every
//! profile, that the loop read its clock once an iteration (its own
//! `now`; the solve reads none), presented and built nothing, made no
//! call on its link (no start, stop, arm or disarm), and kept its link
//! stopped and its one deadline. Before the warm-up one call must ask
//! for the frame that shows the wake and the loop must park on that
//! frame's start, so no other path is timed. The harness counts clock
//! reads only with `metrics`, so the row needs it (perfcheck turns it
//! on). Criterion then times one iteration with its driving, and after
//! each timed batch the setup checks the loop is still parked on the
//! same deadline and made no link call (a timed run that reached the
//! wake would time another path); wall time is advisory (ADR-001).
//!
//! The setup checks a second sample first, on a window of its own: the
//! loop parked on the same wake just after a burst's last frame. Each of
//! its iterations is one refresh after such a frame (a tile moves a pixel
//! a frame), while the link runs for that frame's reading; the start's
//! solve then walks every target up to the after-idle edge (drawables +
//! floor of them, none reaching the wake) before the closed form, the
//! solve's costlier branch, which a long park never takes. The setup
//! checks its iterations as it checks the parked ones, and that they
//! allocate nothing, in every profile; they are in neither the record nor
//! the timing.

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_app::testing::{Env, Harness, Step};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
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
/// Each frame's GPU time (the window's startup frames and the bursts).
const GPU: Duration = Duration::from_millis(1);
/// Bursts in the after-burst sample; one iteration is checked after each.
const BURSTS: u32 = 60;
/// Frames in each burst.
const BURST: u32 = 3;
/// Refreshes after each checked iteration, for the reading to land and
/// the solve to leave the after-idle edge.
const SETTLE: u32 = 8;

/// A tile at `x`; the first asks to paint again at `at` until a frame
/// samples it.
struct Tile {
    at: Option<FrameInstant>,
    x: f32,
}

impl Body for Tile {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if let Some(at) = self.at {
            cx.repaint_at(at);
        }
        cx.fill_rect([self.x, 0.0, 8.0, 8.0], kui_records::Paint::slot(1));
    }
}

struct Root;

impl Body for Root {}

/// The paced idle window, its last tile and its one wake, pending about
/// 30 days out, with the loop parked on the start of the frame that shows
/// it.
fn window() -> (Harness, NodeId, Instant) {
    let mut first = None;
    let mut last = None;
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
                .mount(Some(root), At::End, spec, Tile { at: None, x: 0.0 })
                .expect("the tiles fit the window");
            first.get_or_insert(node);
            last = Some(node);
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
    (harness, last.expect("a tile"), wake)
}

/// `iterations` refreshes of the parked loop, each one whole iteration,
/// checked: one clock read each, no frame, no build, no call on the link,
/// the link stopped and the deadline kept. Returns the allocations.
fn parked(harness: &mut Harness, iterations: u32) -> Snapshot {
    let armed = harness.armed();
    let (calls, reads) = (harness.link_calls(), harness.clock_reads());
    let start = Snapshot::now();
    let mut steps = Step::default();
    for _ in 0..iterations {
        steps.add(black_box(harness.step()));
    }
    let allocs = Snapshot::now().since(start);
    assert_eq!(
        harness.clock_reads() - reads,
        u64::from(iterations),
        "one clock read an iteration, the loop's own: the solve reads none"
    );
    assert_eq!(
        (steps.frames, steps.builds),
        (0, 0),
        "parked, the loop presents and builds nothing"
    );
    assert_eq!(
        harness.link_calls(),
        calls,
        "parked, the loop makes no call on its link: no lock on a window's link thread"
    );
    assert!(
        !harness.link_running() && harness.armed() == armed,
        "parked, the loop keeps its link stopped and its deadline: armed {:?}",
        harness.armed()
    );
    allocs
}

/// The after-burst sample: [`BURSTS`] times a burst of [`BURST`] frames,
/// the last tile a pixel on each, then one refresh of the loop parked
/// just after the burst's last frame, checked as [`parked`] checks one
/// but with the link running for that frame's reading, and with no
/// allocation; then [`SETTLE`] refreshes, after which the loop is parked
/// again with its link stopped.
fn after_burst() {
    let (mut harness, mover, wake) = window();
    let mut sample = Step::default();
    for _ in 0..BURSTS {
        for _ in 0..BURST {
            harness.edit_body::<Tile, _>(mover, LaneBits::from_bits(1 << PAINT), |tile| {
                tile.x = (tile.x + 1.0) % 32.0;
            });
            harness.step();
        }
        // The burst's last frame, a refresh late when the pacer held it.
        let mut late = 0;
        while harness.core().phases().wants_frame() {
            late += 1;
            assert!(late <= 4, "the burst's last frame is made");
            harness.step();
        }
        let armed = harness.armed();
        let (calls, reads) = (harness.link_calls(), harness.clock_reads());
        let step = black_box(harness.step());
        assert_eq!(
            harness.clock_reads() - reads,
            1,
            "just after a burst, one clock read an iteration: the solve reads none"
        );
        assert_eq!(
            (step.frames, step.builds),
            (0, 0),
            "just after a burst, the parked loop presents and builds nothing"
        );
        assert_eq!(
            harness.link_calls(),
            calls,
            "just after a burst, the parked loop makes no call on its link"
        );
        assert!(
            harness.link_running() && harness.armed() == armed,
            "just after a burst, the link runs for the last frame's reading and the \
             deadline stays: armed {:?}",
            harness.armed()
        );
        sample.add(step);
        harness.steps(SETTLE);
        let armed = harness.armed();
        assert!(
            !harness.link_running() && armed.is_some_and(|at| at > harness.now() && at < wake),
            "after the burst the loop parks on the start of the wake's frame: armed {armed:?}"
        );
    }
    let counts = sample.allocs.region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "just after a burst, the parked loop allocates nothing"
    );
}

fn parked_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("app");
    // Made on the first call: listing the row builds nothing.
    let mut idle: Option<(Harness, Option<Instant>, u64)> = None;
    group.bench_function("parked_iteration_paced", move |b| {
        let (harness, armed, calls) = match &mut idle {
            Some(idle) => idle,
            empty => {
                after_burst();
                let (mut harness, _, _) = window();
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
                let calls = harness.link_calls();
                empty.insert((harness, armed, calls))
            }
        };
        b.iter(|| black_box(harness.step()));
        assert!(
            !harness.link_running() && harness.armed() == *armed && harness.link_calls() == *calls,
            "the timed run stays parked on its deadline {armed:?}, with no link call: armed {:?}",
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
