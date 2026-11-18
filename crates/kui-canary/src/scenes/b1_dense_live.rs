//! B1 `tui_dense_live` (W1): six dense live charts in a 3x2 grid under zoom
//! and feed sweeps (`workloads.md` §5 B1).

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
use crate::dense::feed::{DenseFeed, Load};
use crate::dense::{ChartData, dense_workspace};
use crate::feed::due;
use crate::probe::{HarnessProbe, ReplicaReadings};
use crate::scene::{
    CanaryScene, FramePopulation, LiveStimulus, SceneConfig, SceneId, T3Script, Tier, frame_elapsed,
};
use crate::workload::{WorkloadCounters, WorkloadProbe};

/// Logical size of the owner's 3024x1964 panel at scale 2.
pub const LOGICAL_SIZE: (f32, f32) = (1512.0, 982.0);
/// Charts in the grid.
pub const CHARTS: usize = 6;
/// The zoom sweep, in visible bars.
pub const ZOOMS: [usize; 3] = [80, 500, 2_000];
/// Phases in one sweep: each zoom through the three loads.
pub const PHASES: u64 = 9;
/// T1 frames per phase (one second of virtual time).
pub const T1_PHASE_FRAMES: u64 = 60;
/// T1 frames.
pub const T1_FRAMES: u64 = PHASES * T1_PHASE_FRAMES;
/// T3 phase length.
pub const T3_PHASE: Duration = Duration::from_secs(6);

const B1_SCRIPTS: [T3Script; 1] = [T3Script::DenseLive];

/// One of B1's phases: a zoom and a load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Phase {
    /// Visible bars.
    pub zoom: usize,
    /// The feeds' load.
    pub load: Load,
}

impl Phase {
    /// Phase `index`, wrapping after the ninth.
    pub const fn at(index: u64) -> Self {
        let index = (index % PHASES) as usize;
        Self {
            zoom: ZOOMS[index / 3],
            load: Load::SWEEP[index % 3],
        }
    }

    /// The class of the phase's frames.
    pub const fn class(self) -> FramePopulation {
        match self.zoom {
            80 => FramePopulation::Zoom80,
            500 => FramePopulation::Zoom500,
            _ => FramePopulation::Zoom2000,
        }
    }
}

/// Whether offscreen `frame` applies a snapshot its own tick published.
pub fn snapshot_lands_at(frame: u64) -> bool {
    let hz = Phase::at(frame / T1_PHASE_FRAMES).load.snapshot_hz;
    let local = frame % T1_PHASE_FRAMES;
    let before = if local == 0 {
        0
    } else {
        due(frame_elapsed(local - 1), hz)
    };
    due(frame_elapsed(local), hz) > before
}

/// The six feeds and the shared view, stepped by T1's ticks or T3's stimulus thread.
pub struct DenseGroup {
    feeds: Vec<Arc<DenseFeed>>,
    view: Arc<ChartView>,
    entered: AtomicU64,
}

impl DenseGroup {
    /// Enter phase `index` unless the group is in it already.
    fn enter(&self, index: u64) {
        let mark = index.saturating_add(1);
        if self.entered.swap(mark, Ordering::AcqRel) == mark {
            return;
        }
        let phase = Phase::at(index);
        self.view.set_visible(phase.zoom);
        for feed in &self.feeds {
            feed.begin_phase(phase.load);
        }
    }

    /// T1: offscreen `frame`'s phase and its publishes.
    pub fn advance_frame(&self, frame: u64) {
        self.enter(frame / T1_PHASE_FRAMES);
        let elapsed = frame_elapsed(frame % T1_PHASE_FRAMES);
        for feed in &self.feeds {
            feed.advance(elapsed);
        }
    }

    /// The feeds.
    pub fn feeds(&self) -> &[Arc<DenseFeed>] {
        &self.feeds
    }

    /// The shared view.
    pub const fn view(&self) -> &Arc<ChartView> {
        &self.view
    }
}

impl LiveStimulus for DenseGroup {
    fn period(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn step(&self, elapsed: Duration) {
        let index = elapsed.as_nanos() / T3_PHASE.as_nanos();
        let phase_start = T3_PHASE * u32::try_from(index).unwrap_or(u32::MAX);
        self.enter(u64::try_from(index).unwrap_or(u64::MAX));
        let into = elapsed.saturating_sub(phase_start);
        for feed in &self.feeds {
            feed.advance(into);
        }
    }
}

/// B1.
pub struct DenseLiveScene {
    config: SceneConfig,
    group: Arc<DenseGroup>,
    counters: Arc<WorkloadCounters>,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    workload: WorkloadProbe,
    chart_bounds: Mutex<Vec<Rect>>,
}

impl DenseLiveScene {
    /// B1 for `config`.
    pub fn new(config: SceneConfig) -> Self {
        let counters = Arc::new(WorkloadCounters::default());
        let feeds = (0..CHARTS)
            .map(|_| DenseFeed::new(&config.weights, Arc::clone(&counters)))
            .collect();
        Self {
            group: Arc::new(DenseGroup {
                feeds,
                view: ChartView::new(ZOOMS[0]),
                entered: AtomicU64::new(0),
            }),
            chrome: ChromeHandles::new(),
            probe: HarnessProbe::new(T1_FRAMES),
            workload: WorkloadProbe::new(CHARTS as u64, Arc::clone(&counters), T1_FRAMES),
            chart_bounds: Mutex::new(Vec::new()),
            counters,
            config,
        }
    }

    /// The feeds and the shared view.
    pub const fn group(&self) -> &Arc<DenseGroup> {
        &self.group
    }

    /// The T1 class of `frame`.
    pub fn t1_class(frame: u64) -> FramePopulation {
        if frame == 0 {
            FramePopulation::FirstFrame
        } else if snapshot_lands_at(frame) {
            FramePopulation::SnapshotReplace
        } else {
            Phase::at(frame / T1_PHASE_FRAMES).class()
        }
    }
}

impl Scene for DenseLiveScene {
    fn name(&self) -> &'static str {
        SceneId::B1DenseLive.name()
    }

    fn size(&self) -> (f32, f32) {
        LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let charts = self
            .group
            .feeds
            .iter()
            .enumerate()
            .map(|(index, feed)| {
                let chart = DenseChart::new(
                    Arc::clone(feed) as Arc<dyn ChartData>,
                    Arc::clone(&self.group.view),
                    Arc::clone(&self.counters),
                    self.config.weights.grid_lines,
                );
                if index == 0 { chart.compare() } else { chart }
            })
            .collect();
        dense_workspace(charts, &self.chrome)
    }

    fn tick(&self, frame: u64) {
        self.group.advance_frame(frame);
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        self.workload.after_warmup();
        *self.chart_bounds.lock() = bounds_of_all::<DenseChartElement>(harness);
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
        self.workload.before_frame();
    }
}

impl CanaryScene for DenseLiveScene {
    fn id(&self) -> SceneId {
        SceneId::B1DenseLive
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
                .map_or(FramePopulation::LiveTick, T3Script::class),
            Tier::T1 | Tier::T1Cold | Tier::T2 => Self::t1_class(frame),
        }
    }

    fn readings(&self) -> ReplicaReadings {
        let mut readings = self.probe.readings();
        readings.workload = Metric::Measured(self.workload.readings());
        readings
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &B1_SCRIPTS
    }

    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        vec![Arc::clone(&self.group) as Arc<dyn LiveStimulus>]
    }

    fn pointer_region(&self) -> Option<Rect> {
        self.chart_bounds
            .lock()
            .iter()
            .copied()
            .reduce(|all, bounds| all.union(&bounds))
    }

    fn feed_publish_stamps(&self) -> Vec<u64> {
        let mut stamps: Vec<u64> = self
            .group
            .feeds
            .iter()
            .flat_map(|feed| feed.publish_stamps())
            .collect();
        stamps.sort_unstable();
        stamps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weights::ReplicaWeights;

    #[test]
    fn the_t1_script_sweeps_three_zooms_with_their_snapshots() {
        let classes: Vec<FramePopulation> = (0..T1_FRAMES).map(DenseLiveScene::t1_class).collect();
        let count = |class| classes.iter().filter(|c| **c == class).count();
        assert_eq!(count(FramePopulation::FirstFrame), 1);
        assert_eq!(
            count(FramePopulation::SnapshotReplace),
            45,
            "1 + 4 + 10 per zoom"
        );
        assert_eq!(count(FramePopulation::Zoom80), 164);
        assert_eq!(count(FramePopulation::Zoom500), 165);
        assert_eq!(count(FramePopulation::Zoom2000), 165);
    }

    #[test]
    fn each_load_lands_its_snapshots_once_per_phase() {
        for (phase, expected) in [(0_u64, 1), (1, 4), (2, 10)] {
            let landed = (0..T1_PHASE_FRAMES)
                .filter(|local| snapshot_lands_at(phase * T1_PHASE_FRAMES + local))
                .count();
            assert_eq!(landed, expected, "phase {phase}");
        }
    }

    #[test]
    fn phases_pair_each_zoom_with_each_load() {
        assert_eq!(
            Phase::at(0),
            Phase {
                zoom: 80,
                load: Load::LOW
            }
        );
        assert_eq!(
            Phase::at(5),
            Phase {
                zoom: 500,
                load: Load::HIGH
            }
        );
        assert_eq!(Phase::at(8).class(), FramePopulation::Zoom2000);
        assert_eq!(Phase::at(9), Phase::at(0));
    }

    #[test]
    fn the_t3_stimulus_follows_six_second_phases() {
        let scene = DenseLiveScene::new(SceneConfig::t3(
            T3Script::DenseLive,
            ReplicaWeights::default(),
        ));
        let group = Arc::clone(scene.group());
        group.step(Duration::from_secs(13));
        assert_eq!(group.view.visible(), 80, "phase 2: 80 bars at HIGH");
        group.step(Duration::from_secs(19));
        assert_eq!(group.view.visible(), 500, "phase 3: 500 bars at LOW");
        assert_eq!(scene.live_stimuli().len(), 1);
        assert_eq!(scene.t3_scripts(), &[T3Script::DenseLive]);
    }
}
