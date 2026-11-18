//! B4 `tui_scrub_seek` (W4): scrub drags and seek commits over 100k-bar
//! decks (`workloads.md` §5 B4).
//!
//! B3's group, paused, over a 100,000-bar deck per chart. The scrub thumb is
//! dragged across the range at 120 and 1000 Hz, to one move short of its
//! end. Each drag commits with the logged acquisition latencies, and play
//! resumes once the results land.

use std::ops::{Range, RangeInclusive};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kui::component::AnyView;
use kui::layout::Rect;
use kui_perf_harness::Scene;
use kui_perf_schema::Metric;
use kui_test::Harness;
use parking_lot::Mutex;

use crate::census::bounds_of_first;
use crate::chrome::ChromeHandles;
use crate::dense::deck::{Acquisition, Rpc, landing_frame};
use crate::dense::replay::{RANGE_NS, ReplayRig, SeekSink};
use crate::dense::scrub::{ScrubTrackElement, track_point};
use crate::feed::due;
use crate::probe::{HarnessProbe, ReplicaReadings, move_pointer, press_at};
use crate::scene::{
    CanaryScene, FRAME_DT, FramePopulation, LiveStimulus, SceneConfig, SceneId, T3Script, Tier,
    frame_elapsed,
};
use crate::scenes::b1_dense_live::LOGICAL_SIZE;
use crate::scenes::b3_replay_group::{GROUP_CHARTS, ReplayCharts};
use crate::workload::WorkloadProbe;

/// T1's first drag: 1 s at 120 Hz, left to right.
pub const DRAG_A: RangeInclusive<u64> = 1..=60;
/// T1's second drag: 1 s at 1000 Hz, right to left.
pub const DRAG_B: RangeInclusive<u64> = 121..=180;
/// Moves in the 120 Hz drag.
pub const DRAG_A_STEPS: u64 = 120;
/// Moves in the 1000 Hz drag.
pub const DRAG_B_STEPS: u64 = 1_000;
/// T1 frames.
pub const T1_FRAMES: u64 = 241;
/// T3's drag lengths (`WL:458`).
pub const DRAG_LENGTHS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(5)];
/// T3's pause after each commit: past the slowest p95 landing (493 ms) and
/// a second of 1x play.
pub const SEEK_SETTLE: Duration = Duration::from_millis(1_500);

/// T1's commits: (frame, p95).
const COMMITS: [(u64, bool); 2] = [(60, false), (180, true)];
const B4_SCRIPTS: [T3Script; 2] = [
    T3Script::ScrubSeek { hz: 120 },
    T3Script::ScrubSeek { hz: 1000 },
];

/// Drive steps `steps` of a `total`-step drag across the track at window
/// bounds `track`, right to left with `reverse`: step 0 presses, every
/// later step moves, the last step also releases.
pub fn drag(harness: &mut Harness, track: Rect, steps: Range<u64>, total: u64, reverse: bool) {
    for step in steps {
        let along = if reverse { total - 1 - step } else { step };
        let (x, y) = track_point(track, along, total);
        if step == 0 {
            press_at(harness, true, x, y);
        } else {
            move_pointer(harness, x, y);
        }
        if step + 1 == total {
            press_at(harness, false, x, y);
        }
    }
}

/// B4's T3 clock: the acquisition's time and landings, and 1x play.
pub struct SeekClock {
    acquisition: Arc<Acquisition>,
    rig: Arc<ReplayRig>,
    last_ns: AtomicU64,
}

impl LiveStimulus for SeekClock {
    fn period(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn step(&self, elapsed: Duration) {
        self.acquisition.set_now(elapsed);
        self.acquisition.poll();
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let last = self.last_ns.swap(nanos, Ordering::AcqRel);
        self.rig
            .advance(Duration::from_nanos(nanos.saturating_sub(last)));
    }
}

/// B4.
pub struct ScrubSeekScene {
    config: SceneConfig,
    charts: ReplayCharts,
    acquisition: Arc<Acquisition>,
    clock: Arc<SeekClock>,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    workload: WorkloadProbe,
    track: Mutex<Option<Rect>>,
}

impl ScrubSeekScene {
    /// B4 for `config`: paused at mid-range.
    pub fn new(config: SceneConfig) -> Self {
        let charts = ReplayCharts::new(&config.weights, true);
        charts.rig().jump_to(RANGE_NS / 2);
        let acquisition = Acquisition::new(
            Arc::clone(charts.rig()),
            charts.decks().to_vec(),
            Arc::clone(charts.counters()),
        );
        Self {
            clock: Arc::new(SeekClock {
                acquisition: Arc::clone(&acquisition),
                rig: Arc::clone(charts.rig()),
                last_ns: AtomicU64::new(0),
            }),
            acquisition,
            chrome: ChromeHandles::new(),
            probe: HarnessProbe::new(T1_FRAMES),
            workload: WorkloadProbe::new(
                GROUP_CHARTS as u64,
                Arc::clone(charts.counters()),
                T1_FRAMES,
            ),
            track: Mutex::new(None),
            charts,
            config,
        }
    }

    /// The group.
    pub const fn charts(&self) -> &ReplayCharts {
        &self.charts
    }

    /// The acquisition.
    pub const fn acquisition(&self) -> &Arc<Acquisition> {
        &self.acquisition
    }

    /// The T3 clock.
    pub const fn clock(&self) -> &Arc<SeekClock> {
        &self.clock
    }

    /// The T1 class of `frame`.
    pub fn t1_class(frame: u64) -> FramePopulation {
        if frame == 0 {
            return FramePopulation::FirstFrame;
        }
        if DRAG_A.contains(&frame) || DRAG_B.contains(&frame) {
            return FramePopulation::SeekPreview;
        }
        for (commit, p95) in COMMITS {
            let landings = Rpc::ALL.map(|rpc| landing_frame(commit, rpc.latency(p95)));
            if landings.contains(&frame) {
                return FramePopulation::SeekLanding;
            }
            let last = landings.into_iter().max().unwrap_or(commit);
            if frame > commit && frame < last {
                return FramePopulation::LiveTick;
            }
        }
        FramePopulation::Replay1x
    }
}

impl Scene for ScrubSeekScene {
    fn name(&self) -> &'static str {
        SceneId::B4ScrubSeek.name()
    }

    fn size(&self) -> (f32, f32) {
        LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        self.charts.blueprint(
            Arc::clone(&self.acquisition) as Arc<dyn SeekSink>,
            self.config.weights.grid_lines,
            &self.chrome,
        )
    }

    fn tick(&self, frame: u64) {
        self.acquisition.set_now(frame_elapsed(frame));
        self.acquisition.poll();
        self.charts.rig().advance(FRAME_DT);
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        self.workload.after_warmup();
        *self.track.lock() = bounds_of_first::<ScrubTrackElement>(harness);
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
        self.workload.before_frame();
        let Some(track) = *self.track.lock() else {
            return;
        };
        if DRAG_A.contains(&frame) {
            let local = frame - DRAG_A.start();
            drag(
                harness,
                track,
                local * 2..local * 2 + 2,
                DRAG_A_STEPS,
                false,
            );
        } else if DRAG_B.contains(&frame) {
            let local = frame - DRAG_B.start();
            let from = if local == 0 {
                0
            } else {
                due(frame_elapsed(local - 1), 1_000)
            };
            let to = due(frame_elapsed(local), 1_000);
            drag(harness, track, from..to, DRAG_B_STEPS, true);
        }
    }
}

impl CanaryScene for ScrubSeekScene {
    fn id(&self) -> SceneId {
        SceneId::B4ScrubSeek
    }

    fn config(&self) -> &SceneConfig {
        &self.config
    }

    fn frames(&self) -> u64 {
        T1_FRAMES
    }

    fn frame_class(&self, frame: u64) -> FramePopulation {
        match self.config.tier {
            Tier::T3 => self
                .config
                .script
                .map_or(FramePopulation::SeekPreview, T3Script::class),
            Tier::T1 | Tier::T1Cold | Tier::T2 => Self::t1_class(frame),
        }
    }

    fn readings(&self) -> ReplicaReadings {
        let mut readings = self.probe.readings();
        readings.workload = Metric::Measured(self.workload.readings());
        readings
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &B4_SCRIPTS
    }

    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        vec![Arc::clone(&self.clock) as Arc<dyn LiveStimulus>]
    }

    fn drag_track(&self) -> Option<Rect> {
        *self.track.lock()
    }

    fn feed_publish_stamps(&self) -> Vec<u64> {
        self.charts.group().stamps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dense::replay::Playback;
    use crate::dense::scrub::{cursor_at, lane};
    use crate::weights::ReplicaWeights;

    #[test]
    fn the_t1_classes_follow_two_drags_and_their_landings() {
        let classes: Vec<FramePopulation> = (0..T1_FRAMES).map(ScrubSeekScene::t1_class).collect();
        let count = |class| classes.iter().filter(|c| **c == class).count();
        assert_eq!(count(FramePopulation::FirstFrame), 1);
        assert_eq!(count(FramePopulation::SeekPreview), 120);
        assert_eq!(count(FramePopulation::SeekLanding), 8);
        assert_eq!(count(FramePopulation::LiveTick), 27);
        assert_eq!(count(FramePopulation::Replay1x), 85);
        assert_eq!(classes[61], FramePopulation::SeekLanding);
        assert_eq!(classes[64], FramePopulation::LiveTick);
        assert_eq!(classes[67], FramePopulation::Replay1x);
        assert_eq!(classes[209], FramePopulation::SeekLanding);
        assert_eq!(classes[210], FramePopulation::Replay1x);
    }

    #[test]
    fn a_left_to_right_drag_commits_with_a_settle_of_play_ahead() {
        let track = Rect::from_xywh(0.0, 900.0, 1_512.0, 48.0);
        let settle = u64::try_from(SEEK_SETTLE.as_nanos()).expect("ns");
        let t3 = [120, 1_000]
            .into_iter()
            .flat_map(|hz| DRAG_LENGTHS.map(|length| hz * length.as_secs()));
        for total in [DRAG_A_STEPS, DRAG_B_STEPS].into_iter().chain(t3) {
            let (x, _) = track_point(track, total - 1, total);
            let commit = cursor_at(lane(track.size), x - track.origin.x);
            assert!(
                commit + settle <= RANGE_NS,
                "a {total}-step drag commits at {commit}, under a settle from the range's end"
            );
            let (start, _) = track_point(track, 0, total);
            assert_eq!(cursor_at(lane(track.size), start - track.origin.x), 0);
        }
    }

    #[test]
    fn the_ticks_land_the_results_on_their_frames_and_resume_play() {
        let scene = ScrubSeekScene::new(SceneConfig::t1(ReplicaWeights::default()));
        let rig = Arc::clone(scene.charts().rig());
        assert_eq!(rig.cursor_ns(), RANGE_NS / 2);
        assert_eq!(rig.playback(), Playback::Paused);
        for frame in 0..60 {
            scene.tick(frame);
        }
        // What the release in frame 60's `drive_input` does.
        scene.acquisition().commit(RANGE_NS / 4);
        scene.tick(60);
        assert_eq!(scene.acquisition().in_flight(), 4);
        for frame in 61..66 {
            scene.tick(frame);
        }
        assert_eq!(scene.acquisition().in_flight(), 1);
        assert_eq!(rig.playback(), Playback::Paused);
        scene.tick(66);
        assert_eq!(scene.acquisition().in_flight(), 0);
        assert_eq!(rig.playback(), Playback::Speed(1));
        let at = rig.cursor_ns();
        scene.tick(67);
        assert_eq!(
            rig.cursor_ns(),
            at + u64::try_from(FRAME_DT.as_nanos()).expect("ns"),
            "the next tick plays a frame's time"
        );
    }

    #[test]
    fn the_t3_clock_lands_results_and_plays_after_them() {
        let scene = ScrubSeekScene::new(SceneConfig::t3(
            T3Script::ScrubSeek { hz: 120 },
            ReplicaWeights::default(),
        ));
        let clock = Arc::clone(scene.clock());
        clock.step(Duration::from_secs(1));
        scene.acquisition().commit(RANGE_NS / 3);
        clock.step(Duration::from_millis(1_200));
        let rig = scene.charts().rig();
        assert_eq!(rig.playback(), Playback::Speed(1));
        let at = rig.cursor_ns();
        clock.step(Duration::from_millis(1_300));
        assert_eq!(rig.cursor_ns(), at + 100_000_000);
        assert_eq!(scene.live_stimuli().len(), 1);
        assert_eq!(
            scene.t3_scripts(),
            &[
                T3Script::ScrubSeek { hz: 120 },
                T3Script::ScrubSeek { hz: 1000 }
            ]
        );
    }
}
