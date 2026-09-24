//! AT-03's relayout half, offscreen (KUI v2 V1). RS-02 replay re-lays only
//! fired, targeted Layout lanes. At `v2-baseline` this read 360/360 full
//! relayouts (PERF-06): the replay accessibility ticker's registration forced
//! a full relayout on every frame.

use std::sync::Arc;

use kui_canary::scene::{CanaryScene, SceneConfig};
use kui_canary::scenes::rs02_replay::{RELAYOUT_WINDOW, ReplayScene, T1_FRAMES};
use kui_canary::t1::run_t1;
use kui_canary::weights::ReplicaWeights;

#[test]
fn at03_rs02_replay_full_relayouts_stay_within_ten_percent() {
    let scene: Arc<dyn CanaryScene> = Arc::new(ReplayScene::new(SceneConfig::t1(
        ReplicaWeights::calibrated(),
    )));
    let report = run_t1(&scene, T1_FRAMES).expect("rs02 t1");
    assert_eq!(report.readings.relayout_frames, RELAYOUT_WINDOW);
    let passes = report
        .readings
        .full_relayout_passes
        .measured()
        .copied()
        .expect("full relayouts were counted");
    println!("rs02 full relayouts over {RELAYOUT_WINDOW} replay frames: {passes} (0 expected)");
    assert!(
        passes * 10 <= RELAYOUT_WINDOW,
        "AT-03: full relayouts must stay within 10% of replay frames, got {passes}/{RELAYOUT_WINDOW}"
    );
}
