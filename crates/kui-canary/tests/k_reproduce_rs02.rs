//! K-reproduce (V0): RS-02 replay relayouts the whole tree on every frame.

use std::sync::Arc;

use kui_canary::scene::{CanaryScene, SceneConfig};
use kui_canary::scenes::rs02_replay::{RELAYOUT_WINDOW, ReplayScene, T1_FRAMES};
use kui_canary::t1::run_t1;
use kui_canary::weights::ReplicaWeights;

/// PERF-06 at `v2-baseline`: the replay accessibility ticker sits on the layout
/// lane, so every replay frame is a full relayout (measured 360/360 in the
/// app). V1 relayouts only on fired layout lanes; the V1 PR that lands that
/// fix inverts this assertion to AT-03's "full relayouts <= 10% of frames".
#[test]
fn k_reproduce_rs02_replay_relayouts_the_whole_tree_every_frame() {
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
    assert!(
        passes >= RELAYOUT_WINDOW,
        "PERF-06 must reproduce: every one of the 360 replay frames is a full relayout, got {passes}"
    );
}
