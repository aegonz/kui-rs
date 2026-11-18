//! The measured workloads: fixed, deterministic scripts on kui-test's
//! `Harness` over the production frame loop (`HeadlessLoop`: the window's
//! `FrameStep` under its `FrameScheduler`, 120 Hz link, manual clock,
//! current-thread runtime with paused time). No GPU and no window: a frame
//! ends at the published `FrameSnapshot`.
//!
//! Each workload settles its tree, runs unmeasured warm-up frames, then
//! reads the counters around its measured frames. The canary scenes keep
//! their own T1 script (60 Hz frames, two 120 Hz slots each) and report one
//! workload per frame class.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use kui::alloc_counter::AllocSnapshot;
use kui::component::AnyView;
use kui::component::layout::{HStack, VStack};
use kui::component::primitives::TextView;
use kui::composites::Button;
use kui::frame::Lane;
use kui::state::Observable;
use kui::{Reactive, ReactiveContext};
use kui_canary::scene::{CanaryScene, SceneConfig, SceneId};
use kui_canary::scenes::build_scene;
use kui_canary::weights::ReplicaWeights;
use kui_test::Harness;

use crate::compare::WorkloadRun;
use crate::counters::CpuReading;

/// The grid workloads' tree: `ROWS` rows of `COLS` text buttons.
const ROWS: usize = 24;
const COLS: usize = 12;
const CELL_W: f32 = 100.0;
const CELL_H: f32 = 32.0;
/// Grid workloads' frames: warm-up, then measured.
const GRID_WARMUP: u64 = 60;
const GRID_FRAMES: u64 = 240;

/// The canary scenes measured, and the scene frames each runs (all of its
/// T1 script).
const SCENES: [SceneId; 3] = [SceneId::Rs01, SceneId::B1DenseLive, SceneId::Rs07];

/// Workloads that are reported and never gate, with the reason.
pub const ADVISORY: [(&str, &str); 2] = [
    (
        "b1/first_frame",
        "one frame: a single preemption or page fault taken on it moves the \
         count by up to 0.8 % (A/A)",
    ),
    (
        "rs07/upsert",
        "the table source's upsert jobs run on a worker thread, and how many \
         land before each frame depends on scheduling: published frames, \
         allocations and instructions differ from run to run",
    ),
];

fn is_advisory(name: &str) -> bool {
    ADVISORY.iter().any(|(advisory, _)| *advisory == name)
}

/// Every workload name, in report order.
pub fn names() -> Vec<String> {
    let mut names: Vec<String> = ["grid/steady", "grid/leaf", "grid/pointer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for id in SCENES {
        let scene = scene(id);
        let mut classes: Vec<&str> = (0..scene.frames())
            .map(|frame| scene.frame_class(frame).name())
            .collect();
        classes.dedup();
        let mut seen = Vec::new();
        for class in classes {
            if !seen.contains(&class) {
                seen.push(class);
                names.push(format!("{}/{class}", id.short()));
            }
        }
    }
    names
}

/// Run every workload whose name starts with one of `selectors` (all when
/// empty), in report order.
pub fn run(selectors: &[String]) -> Vec<WorkloadRun> {
    let wanted =
        |name: &str| selectors.is_empty() || selectors.iter().any(|s| name.starts_with(s.as_str()));
    let mut runs = Vec::new();
    for kind in [GridKind::Steady, GridKind::Leaf, GridKind::Pointer] {
        if wanted(kind.name()) {
            runs.push(run_grid(kind));
        }
    }
    for id in SCENES {
        let prefix = format!("{}/", id.short());
        if selectors.is_empty()
            || selectors
                .iter()
                .any(|s| s.starts_with(&prefix) || prefix.starts_with(s.as_str()))
        {
            runs.extend(
                run_scene(id)
                    .into_iter()
                    .filter(|run| wanted(&run.workload)),
            );
        }
    }
    runs
}

/// Counters at one instant.
#[derive(Clone, Copy)]
struct Mark {
    cpu: CpuReading,
    alloc: AllocSnapshot,
    at: Instant,
}

impl Mark {
    fn now() -> Self {
        // Wall time first and counters last, so the readings' own cost is
        // the same for every interval.
        let at = Instant::now();
        let alloc = AllocSnapshot::current();
        let cpu = CpuReading::now();
        Self { cpu, alloc, at }
    }
}

/// Totals over measured intervals.
#[derive(Default)]
struct Totals {
    frames: u64,
    published: u64,
    cpu: CpuReading,
    allocs: u64,
    alloc_bytes: u64,
    wall_ns: u64,
}

impl Totals {
    fn add(&mut self, before: Mark, after: Mark, frames: u64, published: u64) {
        self.frames += frames;
        self.published += published;
        self.cpu.add(after.cpu.since(before.cpu));
        let alloc = after.alloc.delta_since(before.alloc);
        self.allocs += alloc.allocs as u64;
        self.alloc_bytes += alloc.alloc_bytes as u64;
        self.wall_ns += after.at.duration_since(before.at).as_nanos() as u64;
    }

    fn into_run(self, workload: String) -> WorkloadRun {
        WorkloadRun {
            advisory: is_advisory(&workload),
            workload,
            frames: self.frames,
            published: self.published,
            process_instructions: self.cpu.process_instructions,
            thread_instructions: self.cpu.thread_instructions,
            process_cycles: self.cpu.process_cycles,
            thread_cycles: self.cpu.thread_cycles,
            allocs: self.allocs,
            alloc_bytes: self.alloc_bytes,
            wall_ns: self.wall_ns,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GridKind {
    /// A frame is asked for (`Lane::Paint`) and nothing in the tree
    /// changed: the frame step's fixed cost over a settled tree (fire,
    /// rebuild with nothing dirty, layout that short-circuits, primitive
    /// emission from the retained paint, publish).
    Steady,
    /// One text leaf's observable changes every frame: one reactive scope
    /// rebuilds, its text re-lays out, and the frame repaints.
    Leaf,
    /// One pointer move per frame through the window's input path, along a
    /// fixed diagonal across the buttons: hit test, hover enter and leave
    /// on the buttons it crosses, and the frames their hover paint asks
    /// for.
    Pointer,
}

impl GridKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Steady => "grid/steady",
            Self::Leaf => "grid/leaf",
            Self::Pointer => "grid/pointer",
        }
    }
}

fn grid(leaf: Observable<u64>) -> Box<dyn AnyView> {
    let rows: Vec<Box<dyn AnyView>> = (0..ROWS)
        .map(|row| {
            let cells: Vec<Box<dyn AnyView>> = (0..COLS)
                .map(|col| -> Box<dyn AnyView> {
                    if row == 0 && col == 0 {
                        let leaf = leaf.clone();
                        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                            TextView::new(format!("tick {}", ctx.read(&leaf)))
                        }))
                    } else {
                        Box::new(Button::text(format!("r{row} c{col}")))
                    }
                })
                .collect();
            Box::new(HStack::new(cells)) as Box<dyn AnyView>
        })
        .collect();
    Box::new(VStack::new(rows))
}

fn run_grid(kind: GridKind) -> WorkloadRun {
    let leaf = Observable::new(0_u64);
    let for_view = leaf.clone();
    let mut harness = Harness::builder()
        .size(CELL_W * COLS as f32, CELL_H * ROWS as f32)
        .deterministic_font()
        .build(move || grid(for_view));
    harness.pump_until_idle();
    let step = |harness: &mut Harness, frame: u64| match kind {
        GridKind::Steady => {
            harness.request_frame(Lane::Paint);
            harness.pump();
        }
        GridKind::Leaf => {
            leaf.set(frame + 1);
            harness.pump();
        }
        GridKind::Pointer => {
            // A diagonal that crosses a new button every few frames, back
            // and forth over the grid.
            let span = (GRID_WARMUP + GRID_FRAMES) as f32;
            let t = frame as f32 / span;
            let x = 5.0 + t * (CELL_W * COLS as f32 - 10.0);
            let y = 5.0 + t * (CELL_H * ROWS as f32 - 10.0);
            let timestamp = harness.next_timestamp();
            let _ = harness.dispatch_unpumped(kui::component::InputEvent::MouseMoved {
                x,
                y,
                timestamp,
            });
            harness.pump();
        }
    };
    for frame in 0..GRID_WARMUP {
        step(&mut harness, frame);
    }
    let mut totals = Totals::default();
    let published_before = harness.frames_rendered();
    let before = Mark::now();
    for frame in GRID_WARMUP..GRID_WARMUP + GRID_FRAMES {
        step(&mut harness, frame);
    }
    let after = Mark::now();
    totals.add(
        before,
        after,
        GRID_FRAMES,
        harness.frames_rendered() - published_before,
    );
    totals.into_run(kind.name().to_owned())
}

fn scene(id: SceneId) -> Arc<dyn CanaryScene> {
    build_scene(id, SceneConfig::t1(ReplicaWeights::calibrated()))
        .unwrap_or_else(|| panic!("{} is a built offscreen scene", id.code()))
}

/// Run `id`'s T1 script on the frame loop and report each frame class.
///
/// Each scene frame is 16.667 ms of the scene's timeline (its feeds and
/// stamps are on a 60 Hz grid), so it runs two native slots of the 120 Hz
/// loop; both are measured. The scene's input helpers hand events to the
/// container directly (`kui_canary::probe`), not through the loop's input
/// path.
fn run_scene(id: SceneId) -> Vec<WorkloadRun> {
    let scene = scene(id);
    scene.setup();
    let (w, h) = scene.size();
    let mut builder = Harness::builder()
        .size(w, h)
        .scale_factor(scene.scale_factor());
    if scene.deterministic_font() {
        builder = builder.deterministic_font();
    }
    let for_view = Arc::clone(&scene);
    let mut harness = builder.build(move || for_view.root_blueprint());
    harness.pump_until_idle();
    scene.after_warmup(&mut harness);
    harness.pump_until_idle();
    let mut classes: BTreeMap<&'static str, (usize, Totals)> = BTreeMap::new();
    for frame in 0..scene.frames() {
        let class = scene.frame_class(frame).name();
        let order = classes.len();
        let published = harness.frames_rendered();
        let before = Mark::now();
        scene.drive_input(&mut harness, frame);
        scene.tick(frame);
        harness.pump();
        harness.pump();
        let after = Mark::now();
        classes
            .entry(class)
            .or_insert_with(|| (order, Totals::default()))
            .1
            .add(before, after, 1, harness.frames_rendered() - published);
    }
    let mut runs: Vec<(usize, WorkloadRun)> = classes
        .into_iter()
        .map(|(class, (order, totals))| (order, totals.into_run(format!("{}/{class}", id.short()))))
        .collect();
    runs.sort_by_key(|(order, _)| *order);
    runs.into_iter().map(|(_, run)| run).collect()
}
