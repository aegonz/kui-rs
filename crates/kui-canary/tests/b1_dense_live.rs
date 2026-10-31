//! B1 through the T1 offscreen tier: its first phase and one frame of the next.

use std::sync::Arc;

use kui::alloc_counter::SystemCountingAllocator;
use kui_canary::scene::{CanaryScene, FrameClass, SceneConfig, SceneId};
use kui_canary::scenes::b1_dense_live::{CHARTS, DenseLiveScene};
use kui_canary::t1::run_t1;
use kui_canary::weights::ReplicaWeights;

/// Counting allocator, as the `kui-canary` binary installs: without it T1
/// records every class's allocations as not captured.
#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

#[test]
fn b1_first_phase_runs_six_dense_charts() {
    let scene: Arc<dyn CanaryScene> = Arc::new(DenseLiveScene::new(SceneConfig::t1(
        ReplicaWeights::calibrated(),
    )));
    let report = run_t1(&scene, 61).expect("b1 t1");
    assert_eq!(report.scene, SceneId::B1DenseLive);
    let classes: Vec<FrameClass> = report.classes.iter().map(|class| class.class).collect();
    assert_eq!(
        classes,
        [
            FrameClass::FirstFrame,
            FrameClass::Zoom80,
            FrameClass::SnapshotReplace
        ]
    );
    let workload = report
        .readings
        .workload
        .measured()
        .expect("B1 measures its workload");
    assert_eq!(workload.charts, CHARTS as u64);
    assert!(
        workload.totals.model_clones >= 61 * 6 * 2,
        "two clones per chart per frame: {}",
        workload.totals.model_clones
    );
    let primitives = workload
        .primitives_per_frame
        .measured()
        .expect("per-frame primitives");
    assert!(
        primitives.p50 >= 5_870,
        "6 x (12 x 80 - 8) series plus 2 x 79 compare: {}",
        primitives.p50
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
