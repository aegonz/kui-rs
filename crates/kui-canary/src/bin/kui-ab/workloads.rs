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
//!
//! The `render/` workloads are the new renderer's instead (kui-render, not
//! the frozen core): a grid scene of `kui-render-bench` drawn into
//! kui-render's retained target on the GPU, headless, with no window and no
//! frame loop.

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
use kui_canary::scenes::{build_scene, rs07_table_100k};
use kui_canary::weights::ReplicaWeights;
use kui_render::{DeviceOptions, DeviceShared};
use kui_render_bench::acceptance::SceneRun as RenderRun;
use kui_render_bench::scenes::MakeGrid;
use kui_render_bench::scenes::lines::LineGrid;
use kui_render_bench::scenes::quads::{GridSize, Phase, QuadGrid, QuadStyle};
use kui_test::Harness;

use kui_counters::cpu::CpuReading;

use crate::compare::WorkloadRun;

/// The grid workloads' tree: `ROWS` rows of `COLS` text buttons.
const ROWS: usize = 24;
const COLS: usize = 12;
const CELL_W: f32 = 100.0;
const CELL_H: f32 = 32.0;
/// Grid workloads' frames: warm-up, then measured.
const GRID_WARMUP: u64 = 60;
const GRID_FRAMES: u64 = 240;
/// Frames of one pass of the pointer along the grid's diagonal (the length
/// of the original single pass: warm-up plus measured).
const POINTER_PASS: u64 = GRID_WARMUP + GRID_FRAMES;

/// Where the pointer is on `frame`: along the grid's diagonal, one pass
/// every `POINTER_PASS` frames, alternately forward and back, so it never
/// jumps.
fn pointer_position(frame: u64) -> (f32, f32) {
    let pass = frame / POINTER_PASS;
    let within = (frame % POINTER_PASS) as f32 / POINTER_PASS as f32;
    let t = if pass.is_multiple_of(2) {
        within
    } else {
        1.0 - within
    };
    let x = t.mul_add(CELL_W * COLS as f32 - 10.0, 5.0);
    let y = t.mul_add(CELL_H * ROWS as f32 - 10.0, 5.0);
    (x, y)
}

/// One canary scene run: which scene, in which form, from which frame of
/// its T1 script to its end. Its workloads are `<scene>/<class><suffix>`.
#[derive(Clone, Copy)]
struct SceneRun {
    id: SceneId,
    /// RS-07 with its source's jobs drained on the frame thread.
    inline_upserts: bool,
    first_frame: u64,
    suffix: &'static str,
}

const SCENE_RUNS: [SceneRun; 4] = [
    SceneRun::whole(SceneId::Rs01),
    SceneRun::whole(SceneId::B1DenseLive),
    SceneRun::whole(SceneId::Rs07),
    // Only the upsert phase: the drag and wheel phases are the threaded
    // run's, and the same work.
    SceneRun {
        id: SceneId::Rs07,
        inline_upserts: true,
        first_frame: rs07_table_100k::UPSERT_START,
        suffix: "_inline",
    },
];

impl SceneRun {
    const fn whole(id: SceneId) -> Self {
        Self {
            id,
            inline_upserts: false,
            first_frame: 0,
            suffix: "",
        }
    }

    fn scene(self) -> Arc<dyn CanaryScene> {
        let config = SceneConfig::t1(ReplicaWeights::calibrated());
        if self.inline_upserts {
            Arc::new(rs07_table_100k::Table100kScene::with_inline_upserts(config))
        } else {
            build_scene(self.id, config)
                .unwrap_or_else(|| panic!("{} is a built offscreen scene", self.id.code()))
        }
    }

    fn workload(self, class: &str) -> String {
        format!("{}/{class}{}", self.id.short(), self.suffix)
    }

    /// Its workloads, in the order their first frames run.
    fn names(self, scene: &dyn CanaryScene) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for frame in self.first_frame..scene.frames() {
            let name = self.workload(scene.frame_class(frame).name());
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }
}

/// Whether a run of workloads `names` is wanted by `selectors` (name
/// prefixes; all when empty).
fn selects(selectors: &[String], name: &str) -> bool {
    selectors.is_empty() || selectors.iter().any(|s| name.starts_with(s.as_str()))
}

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
         allocations and instructions differ from run to run \
         (rs07/upsert_inline gates the same work)",
    ),
];

fn is_advisory(name: &str) -> bool {
    ADVISORY.iter().any(|(advisory, _)| *advisory == name)
}

/// The renderer's workloads, each a grid scene ticking: 100 single-record
/// rewrites a frame.
const RENDER_RUNS: [(&str, MakeGrid); 2] = [
    ("render/rrect_tick", || {
        Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded))
    }),
    ("render/lines_tick", || Box::new(LineGrid::new())),
];

/// Every workload name, in report order.
pub fn names() -> Vec<String> {
    let mut names: Vec<String> = ["grid/steady", "grid/leaf", "grid/pointer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for run in SCENE_RUNS {
        names.extend(run.names(run.scene().as_ref()));
    }
    names.extend(RENDER_RUNS.iter().map(|(name, _)| (*name).to_owned()));
    names
}

/// Run every workload whose name starts with one of `selectors` (all when
/// empty), in report order.
pub fn run(selectors: &[String]) -> Vec<WorkloadRun> {
    let mut runs = Vec::new();
    for kind in [GridKind::Steady, GridKind::Leaf, GridKind::Pointer] {
        if selects(selectors, kind.name()) {
            runs.push(run_grid(kind));
        }
    }
    for run in SCENE_RUNS {
        let scene = run.scene();
        if run
            .names(scene.as_ref())
            .iter()
            .any(|name| selects(selectors, name))
        {
            runs.extend(
                run_scene(run, &scene)
                    .into_iter()
                    .filter(|measured| selects(selectors, &measured.workload)),
            );
        }
    }
    for (name, grid) in RENDER_RUNS {
        if selects(selectors, name) {
            runs.push(run_render(name, grid));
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
    /// Open an interval: wall time, allocations, then the counters, the
    /// frame thread's last, so the marks' own work stays outside it.
    fn start() -> Self {
        let at = Instant::now();
        let alloc = AllocSnapshot::current();
        let cpu = CpuReading::start();
        Self { cpu, alloc, at }
    }

    /// Close an interval in the reverse order.
    fn end() -> Self {
        let cpu = CpuReading::end();
        let alloc = AllocSnapshot::current();
        let at = Instant::now();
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

    /// Measured frames. The pointer workload is the cheapest per frame
    /// (about 371,000 instructions), so the same per-process noise is a
    /// larger share of it; four times the frames (the diagonal walked
    /// forward and back) average it down.
    const fn frames(self) -> u64 {
        match self {
            Self::Steady | Self::Leaf => GRID_FRAMES,
            Self::Pointer => 4 * GRID_FRAMES,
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
            let (x, y) = pointer_position(frame);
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
    let before = Mark::start();
    for frame in GRID_WARMUP..GRID_WARMUP + kind.frames() {
        step(&mut harness, frame);
    }
    let after = Mark::end();
    totals.add(
        before,
        after,
        kind.frames(),
        harness.frames_rendered() - published_before,
    );
    totals.into_run(kind.name().to_owned())
}

/// Run `id`'s T1 script on the frame loop and report each frame class.
///
/// Each scene frame is 16.667 ms of the scene's timeline (its feeds and
/// stamps are on a 60 Hz grid), so it runs two native slots of the 120 Hz
/// loop; both are measured. The scene's input helpers hand events to the
/// container directly (`kui_canary::probe`), not through the loop's input
/// path. Frames before `run.first_frame` are not run.
fn run_scene(run: SceneRun, scene: &Arc<dyn CanaryScene>) -> Vec<WorkloadRun> {
    scene.setup();
    let (w, h) = scene.size();
    let mut builder = Harness::builder()
        .size(w, h)
        .scale_factor(scene.scale_factor());
    if scene.deterministic_font() {
        builder = builder.deterministic_font();
    }
    let for_view = Arc::clone(scene);
    let mut harness = builder.build(move || for_view.root_blueprint());
    harness.pump_until_idle();
    scene.after_warmup(&mut harness);
    harness.pump_until_idle();
    let mut classes: BTreeMap<&'static str, (usize, Totals)> = BTreeMap::new();
    for frame in run.first_frame..scene.frames() {
        let class = scene.frame_class(frame).name();
        let order = classes.len();
        let published = harness.frames_rendered();
        let before = Mark::start();
        scene.drive_input(&mut harness, frame);
        scene.tick(frame);
        harness.pump();
        harness.pump();
        let after = Mark::end();
        classes
            .entry(class)
            .or_insert_with(|| (order, Totals::default()))
            .1
            .add(before, after, 1, harness.frames_rendered() - published);
    }
    let mut runs: Vec<(usize, WorkloadRun)> = classes
        .into_iter()
        .map(|(class, (order, totals))| (order, totals.into_run(run.workload(class))))
        .collect();
    runs.sort_by_key(|(order, _)| *order);
    runs.into_iter().map(|(_, run)| run).collect()
}

/// Run one renderer workload: a window of kui-render on its own device
/// drawing `grid`'s FULL frame, then [`GRID_WARMUP`] and [`GRID_FRAMES`]
/// ticking frames into its retained target.
///
/// A frame is the scene recording its delta, then the renderer's
/// completion check, apply, encode and submit, all on this thread. Each
/// frame starts once the last has completed, and that wait (a spin on the
/// completion check, whose length depends on the GPU) is outside the
/// measured interval: every write is in place and the counts repeat.
/// Metal's own threads (command-buffer completion) run beside it, so the
/// off-thread count is the driver's as well as the renderer's.
///
/// # Panics
///
/// Without a GPU adapter: the workload cannot run.
fn run_render(name: &str, grid: MakeGrid) -> WorkloadRun {
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .unwrap_or_else(|error| panic!("{error}: {name} needs a GPU adapter"));
    let mut run = RenderRun::with_grid(&shared, grid(), 0);
    for _ in 0..GRID_WARMUP {
        run.wait();
        run.frame(Phase::Tick);
    }
    let mut totals = Totals::default();
    for _ in 0..GRID_FRAMES {
        run.wait();
        let before = Mark::start();
        run.frame(Phase::Tick);
        let after = Mark::end();
        // Every frame is submitted: it publishes one frame.
        totals.add(before, after, 1, 1);
    }
    run.wait();
    totals.into_run(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_are_name_prefixes() {
        assert!(selects(&[], "grid/steady"));
        let grid = ["grid/".to_owned()];
        assert!(selects(&grid, "grid/leaf") && !selects(&grid, "rs01/live_tick"));
        // An exact name also selects the names it prefixes.
        let upsert = ["rs07/upsert".to_owned()];
        assert!(selects(&upsert, "rs07/upsert") && selects(&upsert, "rs07/upsert_inline"));
        assert!(!selects(&upsert, "rs07/wheel"));
    }

    #[test]
    fn the_names_list_every_workload_once_and_the_advisory_ones_exist() {
        let names = names();
        for (i, name) in names.iter().enumerate() {
            assert!(!names[..i].contains(name), "{name} twice");
        }
        for (advisory, _) in ADVISORY {
            assert!(names.iter().any(|name| name == advisory), "{advisory}");
        }
        assert!(names.iter().any(|name| name == "rs07/upsert_inline"));
        assert!(!is_advisory("rs07/upsert_inline"), "the inline form gates");
    }

    #[test]
    fn a_grid_run_reports_what_the_names_list() {
        let selectors = ["grid/".to_owned()];
        let runs = run(&selectors);
        let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
        let listed: Vec<String> = names()
            .into_iter()
            .filter(|n| selects(&selectors, n))
            .collect();
        assert_eq!(measured, listed);
        for run in &runs {
            let expected = if run.workload == "grid/pointer" {
                4 * GRID_FRAMES
            } else {
                GRID_FRAMES
            };
            assert_eq!(run.frames, expected, "{}", run.workload);
            assert!(run.published > 0 && run.thread_instructions > 0, "{run:?}");
        }
    }

    #[test]
    fn a_render_run_reports_what_the_names_list() {
        let selectors = ["render/".to_owned()];
        let runs = run(&selectors);
        let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
        assert_eq!(measured, ["render/rrect_tick", "render/lines_tick"]);
        for run in &runs {
            assert_eq!((run.frames, run.published), (GRID_FRAMES, GRID_FRAMES));
            assert!(run.thread_instructions > 0 && run.allocs > 0, "{run:?}");
        }
    }

    #[test]
    fn the_pointer_path_goes_back_and_forth_without_jumping() {
        let points: Vec<(f32, f32)> = (0..GRID_WARMUP + 4 * GRID_FRAMES)
            .map(pointer_position)
            .collect();
        let step = (CELL_W * COLS as f32) / POINTER_PASS as f32;
        for pair in points.windows(2) {
            assert!((pair[1].0 - pair[0].0).abs() <= step, "{pair:?}");
        }
        // It reaches both ends of the diagonal more than once.
        let ends = points.iter().filter(|p| p.0 <= 5.0 + f32::EPSILON).count();
        assert!(ends >= 2, "{ends}");
    }
}
