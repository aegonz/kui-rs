//! B1 through the T1 offscreen tier: its first phase and one frame of the next.

use std::sync::Arc;

use kui::alloc_counter::SystemCountingAllocator;
use kui_canary::dense::paint::{COMPARE_SYMBOLS, DRAWINGS, OUTPUTS_PER_BAR};
use kui_canary::scene::{CanaryScene, FramePopulation, SceneConfig, SceneId};
use kui_canary::scenes::b1_dense_live::{CHARTS, DenseLiveScene};
use kui_canary::t1::run_t1;
use kui_canary::weights::ReplicaWeights;

/// Counting allocator, as the `kui-canary` binary installs: without it T1
/// records every class's allocations as not captured.
#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// T1 renders the tree twice per frame: `Harness::pump_timed` paints it,
/// and `Harness::render_to_image_with_timing` records it again for the
/// pixel renderer (kui-perf-harness `offscreen.rs`). The charts sit under
/// no repaint boundary, so each paints in both, and the workload counters
/// read two paints per frame where a window paints once.
const PAINTS_PER_FRAME: u64 = 2;

#[test]
fn b1_first_phase_runs_six_dense_charts() {
    let weights = ReplicaWeights::calibrated();
    let lines = weights.grid_lines as u64;
    let scene: Arc<dyn CanaryScene> = Arc::new(DenseLiveScene::new(SceneConfig::t1(weights)));
    let report = run_t1(&scene, 61).expect("b1 t1");
    assert_eq!(report.scene, SceneId::B1DenseLive);
    let classes: Vec<FramePopulation> = report.classes.iter().map(|class| class.class).collect();
    assert_eq!(
        classes,
        [
            FramePopulation::FirstFrame,
            FramePopulation::Zoom80,
            FramePopulation::SnapshotReplace
        ]
    );
    let workload = report
        .readings
        .workload
        .measured()
        .expect("B1 measures its workload");
    let charts = CHARTS as u64;
    assert_eq!(workload.charts, charts);
    assert_eq!(
        workload.totals.model_clones,
        61 * charts * 2 * PAINTS_PER_FRAME,
        "two clones per chart per paint"
    );
    // One chart's paint at V = 80: the series (12V - 8), the background and
    // pane fills (5), the time and price grids, the drawings, and the axes
    // (their rect, `lines + 1` price labels, the last-price tag and its
    // label, `lines` time labels). V = 80 has room for every grid line.
    let per_chart =
        (OUTPUTS_PER_BAR as u64 * 80 - 8) + 5 + 2 * lines + DRAWINGS as u64 + 2 * lines + 4;
    let per_paint = charts * per_chart + COMPARE_SYMBOLS as u64 * 79;
    let primitives = workload
        .primitives_per_frame
        .measured()
        .expect("per-frame primitives");
    assert_eq!(
        (primitives.p50, primitives.max),
        (PAINTS_PER_FRAME * per_paint, PAINTS_PER_FRAME * per_paint),
        "six charts at V = 80, one of them comparing two symbols, on every frame"
    );
    assert!(
        workload.totals.prints_published >= 120,
        "20 prints/s on six charts"
    );
    assert_eq!(
        workload.totals.snapshots_published, 6,
        "one 1 Hz snapshot per chart"
    );
    assert!(
        report
            .classes
            .iter()
            .all(|class| class.allocs.is_measured())
    );
}
