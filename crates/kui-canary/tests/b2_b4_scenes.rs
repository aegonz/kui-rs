//! B2-B4 through the T1 offscreen tier: a prefix of each script.

use std::sync::Arc;

use kui_canary::dense::replay::{Playback, RANGE_NS};
use kui_canary::report::CanaryRunReport;
use kui_canary::scene::{CanaryScene, FramePopulation, SceneConfig, SceneId};
use kui_canary::scenes::b2_chart_manipulation::ChartManipulationScene;
use kui_canary::scenes::b3_replay_group::ReplayGroupScene;
use kui_canary::scenes::b4_scrub_seek::ScrubSeekScene;
use kui_canary::t1::run_t1;
use kui_canary::weights::ReplicaWeights;
use kui_canary::workload::WorkloadReadings;

fn config() -> SceneConfig {
    SceneConfig::t1(ReplicaWeights::calibrated())
}

fn classes(report: &CanaryRunReport) -> Vec<FramePopulation> {
    report.classes.iter().map(|class| class.class).collect()
}

fn workload(report: &CanaryRunReport) -> &WorkloadReadings {
    report
        .readings
        .workload
        .measured()
        .expect("B scenes measure their workload")
}

fn has_exactly(found: &[FramePopulation], expected: &[FramePopulation]) {
    assert_eq!(found.len(), expected.len(), "{found:?}");
    for class in expected {
        assert!(found.contains(class), "{class:?} missing from {found:?}");
    }
}

#[test]
fn b2_runs_the_crosshair_then_the_first_pan() {
    let typed = Arc::new(ChartManipulationScene::new(config()));
    let scene: Arc<dyn CanaryScene> = Arc::clone(&typed) as Arc<dyn CanaryScene>;
    let report = run_t1(&scene, 200).expect("b2 t1");
    assert_eq!(report.scene, SceneId::B2ChartManipulation);
    has_exactly(
        &classes(&report),
        &[
            FramePopulation::FirstFrame,
            FramePopulation::Crosshair,
            FramePopulation::CrosshairBurst,
            FramePopulation::Pan,
        ],
    );
    let workload = workload(&report);
    assert!(
        workload.totals.input_events >= 1_100,
        "1,240 moves, a few in the gaps: {}",
        workload.totals.input_events
    );
    assert!(typed.view().pan_bars() > 0, "the pan moved the linked view");
}

#[test]
fn b3_plays_at_1x_and_coalesces_the_bursts() {
    let scene: Arc<dyn CanaryScene> = Arc::new(ReplayGroupScene::new(config()));
    let report = run_t1(&scene, 70).expect("b3 t1");
    assert_eq!(report.scene, SceneId::B3ReplayGroup);
    has_exactly(
        &classes(&report),
        &[
            FramePopulation::FirstFrame,
            FramePopulation::Replay1x,
            FramePopulation::Replay16x,
        ],
    );
    let workload = workload(&report);
    assert!(workload.totals.new_bars > 0);
    let coalesced = workload
        .publications_coalesced_per_frame
        .measured()
        .expect("coalesced per frame");
    assert!(
        coalesced.max >= 4 * 41,
        "a 42-burst on four charts: {}",
        coalesced.max
    );
    assert!(workload.totals.group_frames >= 70);
    assert_eq!(
        workload.totals.group_consistent_frames,
        workload.totals.group_frames
    );
}

#[test]
fn b4_drags_commits_and_lands_four_results() {
    let typed = Arc::new(ScrubSeekScene::new(config()));
    let scene: Arc<dyn CanaryScene> = Arc::clone(&typed) as Arc<dyn CanaryScene>;
    let report = run_t1(&scene, 70).expect("b4 t1");
    let rig = typed.charts().rig();
    assert_eq!(rig.playback(), Playback::Speed(1), "play resumed");
    assert!(
        rig.cursor_ns() < RANGE_NS,
        "the left-to-right drag committed short of the range's end: {}",
        rig.cursor_ns()
    );
    assert_eq!(report.scene, SceneId::B4ScrubSeek);
    has_exactly(
        &classes(&report),
        &[
            FramePopulation::FirstFrame,
            FramePopulation::SeekPreview,
            FramePopulation::SeekLanding,
            FramePopulation::LiveTick,
            FramePopulation::Replay1x,
        ],
    );
    let workload = workload(&report);
    assert_eq!(workload.totals.landings, 4);
    assert_eq!(
        workload.totals.input_events, 0,
        "the drags hit the track, not a chart"
    );
    assert!(workload.totals.group_frames >= 70);
    assert_eq!(
        workload.totals.group_consistent_frames,
        workload.totals.group_frames
    );
}
