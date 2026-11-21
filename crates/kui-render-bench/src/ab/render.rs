//! The renderer's workloads (`kui-render-bench ab`), and the tool that
//! lists them after the host's ([`super::host`]).
//!
//! Each is a scene of this crate drawn into kui-render's retained target on
//! the GPU, headless, with no window and no frame loop: the grids ticking
//! (100 single-record rewrites a frame), the 145,000-quad grid churning (1 %
//! of its segments change size class a frame: its draw list patched in
//! place), and the 2,000-row list scrolling (its encode with cached
//! layers), resizing (every footprint and layer computed again), moving a
//! crosshair and reshaping one row (layered from what changed), and the
//! same list with flush rows resizing (its exact runs layered
//! apart).
//!
//! The grid workloads moved here from kui-ab with their names, frame counts
//! and readings, so they outlive the old core. The host's and the state
//! model's workloads ([`cells`]) run first, in a process that has not
//! opened the GPU yet, so no Metal thread runs beside them.

use kui_render::{DeviceOptions, DeviceShared};

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};
use super::{Tool, cells, host};
use crate::acceptance::SceneRun;
use crate::scenes::MakeGrid;
use crate::scenes::lines::LineGrid;
use crate::scenes::list::{ListScene, ListSize, ListStyle};
use crate::scenes::quads::{GridSize, Phase, QuadGrid, QuadStyle};

/// Unmeasured frames before the measured ones.
const WARMUP: u64 = 60;
/// Measured frames.
const FRAMES: u64 = 240;

/// The workloads: a name, its scene and the phase each frame runs.
const RUNS: [(&str, MakeGrid, Phase); 8] = [
    (
        "render/rrect_tick",
        || Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded)),
        Phase::Tick,
    ),
    (
        "render/lines_tick",
        || Box::new(LineGrid::new()),
        Phase::Tick,
    ),
    (
        "render/quads_145k_churn",
        || Box::new(QuadGrid::new(GridSize::K145)),
        Phase::Churn,
    ),
    (
        "render/list_2k_scroll",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::FullScroll,
    ),
    (
        "render/list_2k_resize",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::Resize,
    ),
    (
        "render/list_2k_move",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::Move,
    ),
    (
        "render/list_2k_reshape",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::Reshape,
    ),
    (
        "render/list_flush_2k_resize",
        || Box::new(ListScene::with_style(ListSize::Rows2k, ListStyle::FLUSH[0])),
        Phase::Resize,
    ),
];

/// `kui-render-bench ab`.
pub const TOOL: Tool = Tool {
    name: "kui-render-bench ab",
    run_args: &["ab", "run"],
    names,
    advisory: &[],
    run,
};

fn names() -> Vec<String> {
    host::NAMES
        .into_iter()
        .chain(cells::NAMES)
        .chain(RUNS.iter().map(|(name, _, _)| *name))
        .map(str::to_owned)
        .collect()
}

/// Whether a workload `name` is wanted by `selectors` (name prefixes; all
/// when empty).
fn selects(selectors: &[String], name: &str) -> bool {
    selectors.is_empty() || selectors.iter().any(|s| name.starts_with(s.as_str()))
}

fn run(selectors: &[String]) -> Vec<WorkloadRun> {
    let host = host::NAMES
        .into_iter()
        .filter(|name| selects(selectors, name))
        .map(|name| host::run_one(name, TOOL.is_advisory(name)));
    let cells = cells::NAMES
        .into_iter()
        .filter(|name| selects(selectors, name))
        .map(|name| cells::run_one(name, TOOL.is_advisory(name)));
    let render = RUNS
        .into_iter()
        .filter(|(name, _, _)| selects(selectors, name))
        .map(|(name, grid, phase)| run_one(name, grid, phase));
    host.chain(cells).chain(render).collect()
}

/// Run one workload: a window of kui-render on its own device drawing
/// `grid`'s FULL frame, then [`WARMUP`] and [`FRAMES`] frames of `phase`
/// into its retained target.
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
fn run_one(name: &str, grid: MakeGrid, phase: Phase) -> WorkloadRun {
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .unwrap_or_else(|error| panic!("{error}: {name} needs a GPU adapter"));
    let mut run = SceneRun::with_grid(&shared, grid(), 0);
    for _ in 0..WARMUP {
        run.wait();
        run.frame(phase);
    }
    let mut tally = Tally::default();
    for _ in 0..FRAMES {
        run.wait();
        let before = Mark::start();
        run.frame(phase);
        let after = Mark::end();
        // Every frame is submitted: it publishes one frame.
        tally.add(before, after, 1, 1);
    }
    run.wait();
    tally.into_run(name.to_owned(), TOOL.is_advisory(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_are_name_prefixes() {
        assert!(selects(&[], "render/rrect_tick"));
        let lines = ["render/lines".to_owned()];
        assert!(selects(&lines, "render/lines_tick") && !selects(&lines, "render/rrect_tick"));
        assert!(selects(&["host/".to_owned()], "host/idle_tick"));
        assert_eq!(
            names(),
            [
                "host/idle_tick",
                "host/pointer_frame",
                "core/cell_store",
                "core/cell_store_equal",
                "core/rows_1k_none",
                "core/rows_1k_1pct",
                "core/rows_1k_all",
                "core/rows_4k_none",
                "core/rows_4k_1pct",
                "core/rows_4k_all",
                "core/layout_leaf_1k",
                "core/layout_resize_1k",
                "core/layout_grid_auto_1k",
                "core/pointer_1k",
                "core/hit_100k",
                "core/hit_100k_append",
                "core/reconcile_10k_equal",
                "core/reconcile_10k_one",
                "render/rrect_tick",
                "render/lines_tick",
                "render/quads_145k_churn",
                "render/list_2k_scroll",
                "render/list_2k_resize",
                "render/list_2k_move",
                "render/list_2k_reshape",
                "render/list_flush_2k_resize"
            ]
        );
        assert!(TOOL.advisory.is_empty());
    }
}
