//! B3 `tui_replay_group` (W3): a four-chart replay group under playback
//! (`workloads.md` §5 B3).
//!
//! Charts at 1 s, 1 min, 5 min and 100-tick bars with a scrub track, played
//! 30 s each at 1x, 16x, 64x and 1024x and through skip-quiet climbs, under
//! acquisition bursts and a 120 Hz crosshair.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kui::component::AnyView;
use kui::layout::Rect;
use kui_perf_harness::Scene;
use kui_perf_schema::Metric;
use kui_test::Harness;
use parking_lot::Mutex;

use crate::census::bounds_of_all;
use crate::chrome::ChromeHandles;
use crate::dense::chart::{ChartView, DenseChart, DenseChartElement};
use crate::dense::deck::Deck;
use crate::dense::replay::{
    GROUP, Playback, PublicationBursts, QUIET_LEAD_NS, ReplayGroup, ReplayRig, ReplaySource,
    SeekSink, next_quiet_start,
};
use crate::dense::scrub::ScrubTrack;
use crate::dense::{ChartData, group_workspace};
use crate::probe::{HarnessProbe, ReplicaReadings, move_pointer};
use crate::scene::{
    CanaryScene, FRAME_DT, FramePopulation, LiveStimulus, SceneConfig, SceneId, T3Script, Tier,
    frame_elapsed,
};
use crate::scenes::b1_dense_live::LOGICAL_SIZE;
use crate::t3::pointer::GridSweep;
use crate::weights::ReplicaWeights;
use crate::workload::{WorkloadCounters, WorkloadProbe};

/// Charts in the group.
pub const GROUP_CHARTS: usize = 4;
/// Visible bars on every chart.
pub const GROUP_VISIBLE: usize = 500;
/// Rows of charts the crosshair alternates between.
pub const GROUP_ROWS: u32 = 2;
/// The crosshair's rate (`WL:448`).
pub const CROSSHAIR_HZ: u32 = 120;
/// The speed ladder (`WL:449`).
pub const SPEEDS: [u64; 4] = [1, 16, 64, 1_024];
/// T1 frames per speed phase (one second of virtual time).
pub const T1_PHASE_FRAMES: u64 = 60;
/// The T1 frame that starts the skip-quiet climb.
pub const SKIP_QUIET_FRAME: u64 = 241;
/// T1 frames: frame 0, the four speeds, then 150 frames of skip-quiet.
pub const T1_FRAMES: u64 = 391;
/// T3 phase length.
pub const T3_PHASE: Duration = Duration::from_secs(30);
/// T3: the skip-quiet phase climbs a fresh quiet stretch this often.
pub const T3_CLIMB_EVERY: Duration = Duration::from_secs(5);

const SPEED_CLASSES: [FramePopulation; 4] = [
    FramePopulation::Replay1x,
    FramePopulation::Replay16x,
    FramePopulation::Replay64x,
    FramePopulation::Replay1024x,
];
const B3_SCRIPTS: [T3Script; 1] = [T3Script::ReplayGroup];

/// Jump to 0.25 s before the next quiet stretch and start skip-quiet.
pub fn climb(rig: &ReplayRig) {
    rig.jump_to(next_quiet_start(rig.cursor_ns()).saturating_sub(QUIET_LEAD_NS));
    rig.set(Playback::SkipQuiet);
}

/// B3 and B4's group: four sources over one replay group, their linked
/// view, and the rig that moves the playhead.
pub struct ReplayCharts {
    group: Arc<ReplayGroup>,
    rig: Arc<ReplayRig>,
    sources: Vec<Arc<ReplaySource>>,
    decks: Vec<Arc<Deck>>,
    view: Arc<ChartView>,
    counters: Arc<WorkloadCounters>,
}

impl ReplayCharts {
    /// The group at [`GROUP`]'s timeframes; with `decks`, each chart seeks
    /// through its own 100k-bar deck (B4).
    pub fn new(weights: &ReplicaWeights, decks: bool) -> Self {
        let counters = Arc::new(WorkloadCounters::default());
        let group = ReplayGroup::new();
        let decks: Vec<Arc<Deck>> = if decks {
            (0..GROUP_CHARTS).map(Deck::new).collect()
        } else {
            Vec::new()
        };
        let sources = GROUP
            .iter()
            .enumerate()
            .map(|(index, &timeframe)| {
                ReplaySource::new(
                    Arc::clone(&group),
                    timeframe,
                    decks.get(index).cloned(),
                    weights,
                    Arc::clone(&counters),
                )
            })
            .collect();
        Self {
            rig: ReplayRig::new(Arc::clone(&group)),
            group,
            sources,
            decks,
            view: ChartView::new(GROUP_VISIBLE),
            counters,
        }
    }

    /// The publication cell.
    pub const fn group(&self) -> &Arc<ReplayGroup> {
        &self.group
    }

    /// The rig.
    pub const fn rig(&self) -> &Arc<ReplayRig> {
        &self.rig
    }

    /// The decks (empty for B3).
    pub fn decks(&self) -> &[Arc<Deck>] {
        &self.decks
    }

    /// What the charts and the track count.
    pub const fn counters(&self) -> &Arc<WorkloadCounters> {
        &self.counters
    }

    /// The window: the four charts, and a track that sends drags to `sink`.
    pub fn blueprint(
        &self,
        sink: Arc<dyn SeekSink>,
        grid_lines: usize,
        chrome: &ChromeHandles,
    ) -> Box<dyn AnyView> {
        let charts: Vec<DenseChart> = self
            .sources
            .iter()
            .map(|source| {
                DenseChart::new(
                    Arc::clone(source) as Arc<dyn ChartData>,
                    Arc::clone(&self.view),
                    Arc::clone(&self.counters),
                    grid_lines,
                )
            })
            .collect();
        let marks = charts.iter().map(DenseChart::rendered_mark).collect();
        let track = ScrubTrack::new(
            Arc::clone(&self.group),
            sink,
            marks,
            Arc::clone(&self.counters),
        );
        group_workspace(charts, track, chrome)
    }
}

/// B3's T3 schedule: 30 s at each speed, then skip-quiet climbs every 5 s.
pub struct ReplaySchedule {
    rig: Arc<ReplayRig>,
    entered: AtomicU64,
    last_ns: AtomicU64,
}

impl ReplaySchedule {
    /// A schedule that has not started.
    pub fn new(rig: Arc<ReplayRig>) -> Arc<Self> {
        Arc::new(Self {
            rig,
            entered: AtomicU64::new(0),
            last_ns: AtomicU64::new(0),
        })
    }

    /// The playback of T3 phase `index`; the fifth and later skip quiet.
    pub fn playback(index: u64) -> Playback {
        usize::try_from(index)
            .ok()
            .and_then(|index| SPEEDS.get(index))
            .map_or(Playback::SkipQuiet, |&speed| Playback::Speed(speed))
    }
}

impl LiveStimulus for ReplaySchedule {
    fn period(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn step(&self, elapsed: Duration) {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let segment = nanos / u64::try_from(T3_CLIMB_EVERY.as_nanos()).unwrap_or(u64::MAX) + 1;
        if self.entered.swap(segment, Ordering::AcqRel) != segment {
            let phase = nanos / u64::try_from(T3_PHASE.as_nanos()).unwrap_or(u64::MAX);
            match Self::playback(phase) {
                Playback::SkipQuiet => climb(&self.rig),
                playback => self.rig.set(playback),
            }
        }
        let last = self.last_ns.swap(nanos, Ordering::AcqRel);
        self.rig
            .advance(Duration::from_nanos(nanos.saturating_sub(last)));
    }
}

/// B3.
pub struct ReplayGroupScene {
    config: SceneConfig,
    charts: ReplayCharts,
    bursts: Arc<PublicationBursts>,
    schedule: Arc<ReplaySchedule>,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    workload: WorkloadProbe,
    region: Mutex<Option<Rect>>,
}

impl ReplayGroupScene {
    /// B3 for `config`.
    pub fn new(config: SceneConfig) -> Self {
        let charts = ReplayCharts::new(&config.weights, false);
        Self {
            bursts: PublicationBursts::new(Arc::clone(charts.group())),
            schedule: ReplaySchedule::new(Arc::clone(charts.rig())),
            chrome: ChromeHandles::new(),
            probe: HarnessProbe::new(T1_FRAMES),
            workload: WorkloadProbe::new(
                GROUP_CHARTS as u64,
                Arc::clone(charts.counters()),
                T1_FRAMES,
            ),
            region: Mutex::new(None),
            charts,
            config,
        }
    }

    /// The group.
    pub const fn charts(&self) -> &ReplayCharts {
        &self.charts
    }

    /// The bursts.
    pub const fn bursts(&self) -> &Arc<PublicationBursts> {
        &self.bursts
    }

    /// The T1 class of `frame`.
    pub fn t1_class(frame: u64) -> FramePopulation {
        match frame {
            0 => FramePopulation::FirstFrame,
            frame if frame >= SKIP_QUIET_FRAME => FramePopulation::SkipQuiet,
            frame => SPEED_CLASSES[((frame - 1) / T1_PHASE_FRAMES) as usize],
        }
    }
}

impl Scene for ReplayGroupScene {
    fn name(&self) -> &'static str {
        SceneId::B3ReplayGroup.name()
    }

    fn size(&self) -> (f32, f32) {
        LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        self.charts.blueprint(
            Arc::clone(self.charts.rig()) as Arc<dyn SeekSink>,
            self.config.weights.grid_lines,
            &self.chrome,
        )
    }

    fn tick(&self, frame: u64) {
        let rig = self.charts.rig();
        if frame == SKIP_QUIET_FRAME {
            climb(rig);
        } else if frame > 0
            && frame < SKIP_QUIET_FRAME
            && (frame - 1).is_multiple_of(T1_PHASE_FRAMES)
        {
            rig.set(Playback::Speed(
                SPEEDS[((frame - 1) / T1_PHASE_FRAMES) as usize],
            ));
        }
        if frame > 0 {
            rig.advance(FRAME_DT);
        }
        self.bursts.step(frame_elapsed(frame));
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        self.workload.after_warmup();
        *self.region.lock() = bounds_of_all::<DenseChartElement>(harness)
            .into_iter()
            .reduce(|all, bounds| all.union(&bounds));
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
        self.workload.before_frame();
        let Some(region) = *self.region.lock() else {
            return;
        };
        if frame == 0 {
            return;
        }
        let sweep = GridSweep {
            region,
            rows: GROUP_ROWS,
            hz: CROSSHAIR_HZ,
        };
        for step in (frame - 1) * 2..frame * 2 {
            let (x, y) = sweep.position(step);
            move_pointer(harness, x, y);
        }
    }
}

impl CanaryScene for ReplayGroupScene {
    fn id(&self) -> SceneId {
        SceneId::B3ReplayGroup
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
                .map_or(FramePopulation::Replay, T3Script::class),
            Tier::T1 | Tier::T1Cold | Tier::T2 => Self::t1_class(frame),
        }
    }

    fn readings(&self) -> ReplicaReadings {
        let mut readings = self.probe.readings();
        readings.workload = Metric::Measured(self.workload.readings());
        readings
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &B3_SCRIPTS
    }

    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        vec![
            Arc::clone(&self.schedule) as Arc<dyn LiveStimulus>,
            Arc::clone(&self.bursts) as Arc<dyn LiveStimulus>,
        ]
    }

    fn pointer_region(&self) -> Option<Rect> {
        *self.region.lock()
    }

    fn feed_publish_stamps(&self) -> Vec<u64> {
        self.charts.group().stamps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dense::replay::NS_PER_S;

    #[test]
    fn the_t1_classes_climb_the_ladder_then_skip_quiet() {
        let classes: Vec<FramePopulation> =
            (0..T1_FRAMES).map(ReplayGroupScene::t1_class).collect();
        let count = |class| classes.iter().filter(|c| **c == class).count();
        assert_eq!(count(FramePopulation::FirstFrame), 1);
        assert_eq!(count(FramePopulation::Replay1x), 60);
        assert_eq!(count(FramePopulation::Replay16x), 60);
        assert_eq!(count(FramePopulation::Replay64x), 60);
        assert_eq!(count(FramePopulation::Replay1024x), 60);
        assert_eq!(count(FramePopulation::SkipQuiet), 150);
        assert_eq!(
            classes[SKIP_QUIET_FRAME as usize],
            FramePopulation::SkipQuiet
        );
    }

    #[test]
    fn t1_reaches_1024x_then_climbs_one_quiet_stretch() {
        let scene = ReplayGroupScene::new(SceneConfig::t1(ReplicaWeights::default()));
        for frame in 0..SKIP_QUIET_FRAME {
            scene.tick(frame);
        }
        assert_eq!(scene.charts().rig().cursor_ns(), 1_105_022_100_000);
        assert_eq!(scene.charts().rig().playback(), Playback::Speed(1_024));
        for frame in SKIP_QUIET_FRAME..T1_FRAMES {
            scene.tick(frame);
        }
        assert_eq!(scene.charts().rig().cursor_ns(), 1_800_100_002_000);
        assert_eq!(scene.bursts().issued(), 1_926);
        assert_eq!(scene.charts().group().latest().seq, 2_317);
    }

    #[test]
    fn the_t3_schedule_climbs_the_ladder_in_30_s_phases() {
        let charts = ReplayCharts::new(&ReplicaWeights::default(), false);
        let schedule = ReplaySchedule::new(Arc::clone(charts.rig()));
        schedule.step(Duration::from_secs(1));
        assert_eq!(charts.rig().playback(), Playback::Speed(1));
        assert_eq!(charts.rig().cursor_ns(), NS_PER_S);
        schedule.step(Duration::from_secs(31));
        assert_eq!(charts.rig().playback(), Playback::Speed(16));
        assert_eq!(charts.rig().cursor_ns(), 481 * NS_PER_S);
        schedule.step(Duration::from_secs(121));
        assert_eq!(charts.rig().playback(), Playback::SkipQuiet);
        assert_eq!(
            charts.rig().cursor_ns(),
            769_750_000_000,
            "jumped to 679.75 s, then 90 s at 1x"
        );
    }

    #[test]
    fn t3_runs_the_schedule_and_the_bursts() {
        let scene = ReplayGroupScene::new(SceneConfig::t3(
            T3Script::ReplayGroup,
            ReplicaWeights::default(),
        ));
        assert_eq!(scene.live_stimuli().len(), 2);
        assert_eq!(scene.t3_scripts(), &[T3Script::ReplayGroup]);
        assert_eq!(scene.frame_class(5), FramePopulation::Replay);
    }
}
