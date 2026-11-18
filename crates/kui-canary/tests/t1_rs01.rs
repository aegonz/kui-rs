//! RS-01 through the T1 offscreen tier.

use std::sync::Arc;

use kui_canary::scene::{CanaryScene, FramePopulation, SceneConfig, SceneId, Tier};
use kui_canary::scenes::rs01_charts_live::ChartsLiveScene;
use kui_canary::t1::run_t1;
use kui_canary::weights::ReplicaWeights;
use kui_perf_schema::Metric;

#[test]
fn rs01_t1_run_is_valid_and_client_app_sized() {
    let scene: Arc<dyn CanaryScene> = Arc::new(ChartsLiveScene::new(SceneConfig::t1(
        ReplicaWeights::calibrated(),
    )));
    let report = run_t1(&scene, 150).expect("rs01 t1");
    assert_eq!(report.scene, SceneId::Rs01);
    assert_eq!(report.tier, Tier::T1);
    let elements = report
        .readings
        .element_count
        .measured()
        .copied()
        .expect("element count");
    assert!(
        elements >= 520,
        "RS-01 must be at least client-app's 520 elements (GA2): {elements}"
    );
    assert_eq!(report.readings.boundary_sections, Metric::Measured(6));
    let classes: Vec<FramePopulation> = report.classes.iter().map(|class| class.class).collect();
    for class in [
        FramePopulation::LiveTick,
        FramePopulation::Crosshair,
        FramePopulation::Population,
    ] {
        assert!(
            classes.contains(&class),
            "{class:?} missing from {classes:?}"
        );
    }
}
