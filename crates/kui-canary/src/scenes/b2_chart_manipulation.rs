//! B2 `tui_chart_manipulation` (W2): B1's six live charts under input
//! (`workloads.md` §5 B2).
//!
//! A crosshair sweep at 120 and 1000 Hz, a trackpad pan with its momentum
//! tail, a pinch, a price-axis drag and six backfill pages landing in one
//! frame.

use std::ops::{Range, RangeInclusive};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui::component::{AnyView, EventTimestamp, PointerGestureEvent};
use kui::layout::Rect;
use kui_perf_harness::Scene;
use kui_perf_schema::Metric;
use kui_test::Harness;
use parking_lot::Mutex;

use crate::census::bounds_of_all;
use crate::chart::paint::AXIS_WIDTH;
use crate::chrome::ChromeHandles;
use crate::dense::chart::{ChartView, DenseChart, DenseChartElement};
use crate::dense::feed::{DenseFeed, Load};
use crate::dense::{ChartData, dense_workspace};
use crate::feed::due;
use crate::probe::{HarnessProbe, ReplicaReadings, gesture, move_pointer, press_at};
use crate::scene::{
    CanaryScene, FramePopulation, LiveStimulus, SceneConfig, SceneId, T3Script, Tier, frame_elapsed,
};
use crate::scenes::b1_dense_live::{CHARTS, LOGICAL_SIZE};
use crate::t3::pointer::GridSweep;
use crate::weights::ReplicaWeights;
use crate::workload::{WorkloadCounters, WorkloadProbe};

/// Visible bars at rest.
pub const START_VISIBLE: usize = 500;
/// Rows of charts the crosshair alternates between.
pub const GRID_ROWS: u32 = 2;
/// The trackpad's rate, and the slow crosshair's.
pub const GESTURE_HZ: u32 = 120;
/// The fast crosshair's rate.
pub const BURST_HZ: u32 = 1_000;
/// One gesture cycle at 120 Hz: 12 s.
pub const CYCLE_STEPS: u64 = 1_440;
/// Pan per update of the 2 s pan, in points.
pub const PAN_STEP: f32 = 6.0;
/// Momentum decay per update.
pub const MOMENTUM_DECAY: f32 = 0.94;
/// Pan per update toward the oldest resident bar.
pub const BACKFILL_PAN_STEP: f32 = 80.0;
/// Pan per update back to the newest bar.
pub const RETURN_PAN_STEP: f32 = 100.0;
/// The cycle step whose T1 frame lands the waiting pages.
pub const BACKFILL_STEP: u64 = 800;
/// T3: waiting pages land together this long after the request (FetchBars
/// p95, `WL:248`; an estimate for a backfill page).
pub const BACKFILL_LATENCY: Duration = Duration::from_millis(91);

const PAN: RangeInclusive<u64> = 0..=240;
const MOMENTUM: RangeInclusive<u64> = 241..=360;
const PINCH: RangeInclusive<u64> = 361..=598;
const AXIS: RangeInclusive<u64> = 599..=720;
const BACKFILL_PAN: RangeInclusive<u64> = 721..=782;
const RETURN_PAN: RangeInclusive<u64> = 900..=959;
/// The pinch's legs: (updates, magnification over the leg). 500 → 80,
/// 80 → 2,000, 2,000 → 80, 80 → 500.
const PINCH_LEGS: [(u64, f64); 4] = [(58, 6.25), (60, 0.04), (60, 25.0), (58, 0.16)];
/// Axis-drag moves each way, 1 pt each.
const AXIS_MOVES: u64 = 60;

/// T1 frames of the 120 Hz crosshair.
pub const CROSSHAIR_FRAMES: RangeInclusive<u64> = 1..=120;
/// T1 frames of the 1000 Hz crosshair.
pub const BURST_FRAMES: RangeInclusive<u64> = 121..=180;
/// The T1 frame of the cycle's first two steps.
pub const GESTURE_FIRST_FRAME: u64 = 181;
/// T1 frames: the crosshair, then cycle steps 0-969.
pub const T1_FRAMES: u64 = 666;
/// The T1 frame whose tick lands the pages.
pub const BACKFILL_FRAME: u64 = GESTURE_FIRST_FRAME + BACKFILL_STEP / 2;

const B2_SCRIPTS: [T3Script; 3] = [
    T3Script::ChartCrosshair { hz: 120 },
    T3Script::ChartCrosshair { hz: 1000 },
    T3Script::ChartGestures,
];

/// One input of the gesture cycle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GestureInput {
    /// Nothing.
    Rest,
    /// `PanZoomStart` at the target chart's center.
    Start,
    /// `PanZoomUpdate` with this horizontal pan in points (positive: older bars).
    Pan(f32),
    /// `PanZoomUpdate` with this scale delta (positive magnifies).
    Pinch(f32),
    /// `PanZoomEnd`.
    End,
    /// A left press on the price axis.
    AxisPress,
    /// The pointer this many points below the press.
    AxisMove(f32),
    /// The left release where the drag started.
    AxisRelease,
}

/// Input `step` of the 120 Hz gesture cycle.
pub fn gesture_input(step: u64) -> GestureInput {
    let step = step % CYCLE_STEPS;
    let starts = [
        *PAN.start(),
        *PINCH.start(),
        *BACKFILL_PAN.start(),
        *RETURN_PAN.start(),
    ];
    let ends = [
        *MOMENTUM.end(),
        *PINCH.end(),
        *BACKFILL_PAN.end(),
        *RETURN_PAN.end(),
    ];
    if starts.contains(&step) {
        GestureInput::Start
    } else if ends.contains(&step) {
        GestureInput::End
    } else if PAN.contains(&step) {
        GestureInput::Pan(PAN_STEP)
    } else if MOMENTUM.contains(&step) {
        let tail = i32::try_from(step - *PAN.end()).unwrap_or(i32::MAX);
        GestureInput::Pan(PAN_STEP * MOMENTUM_DECAY.powi(tail))
    } else if PINCH.contains(&step) {
        GestureInput::Pinch(pinch_delta(step - *PINCH.start()))
    } else if AXIS.contains(&step) {
        axis_input(step - *AXIS.start())
    } else if BACKFILL_PAN.contains(&step) {
        GestureInput::Pan(BACKFILL_PAN_STEP)
    } else if RETURN_PAN.contains(&step) {
        GestureInput::Pan(-RETURN_PAN_STEP)
    } else {
        GestureInput::Rest
    }
}

/// Scale delta of pinch update `update` (1-236).
fn pinch_delta(update: u64) -> f32 {
    let mut first = 1;
    for (count, factor) in PINCH_LEGS {
        if update < first + count {
            return (factor.powf(1.0 / count as f64) - 1.0) as f32;
        }
        first += count;
    }
    0.0
}

fn axis_input(moved: u64) -> GestureInput {
    match moved {
        0 => GestureInput::AxisPress,
        moved if moved > 2 * AXIS_MOVES => GestureInput::AxisRelease,
        moved if moved <= AXIS_MOVES => GestureInput::AxisMove(moved as f32),
        moved => GestureInput::AxisMove((2 * AXIS_MOVES - moved) as f32),
    }
}

/// The class of a T1 frame whose first cycle step is `step`.
pub fn step_class(step: u64) -> FramePopulation {
    let step = step % CYCLE_STEPS;
    if PAN.contains(&step) || BACKFILL_PAN.contains(&step) || RETURN_PAN.contains(&step) {
        FramePopulation::Pan
    } else if MOMENTUM.contains(&step) {
        FramePopulation::PanMomentum
    } else if PINCH.contains(&step) {
        FramePopulation::Pinch
    } else if AXIS.contains(&step) {
        FramePopulation::AxisDrag
    } else {
        FramePopulation::LiveTick
    }
}

/// Where the axis drag presses: the price axis's middle, a third down the chart.
pub fn axis_point(chart: Rect) -> (f32, f32) {
    (
        AXIS_WIDTH.mul_add(-0.5, chart.right()),
        chart.size.height.mul_add(0.3, chart.origin.y),
    )
}

/// The trackpad event of `input` on `chart`, if `input` is a gesture phase.
pub fn gesture_event(
    input: GestureInput,
    chart: Rect,
    timestamp: EventTimestamp,
) -> Option<PointerGestureEvent> {
    let at = chart.center();
    let (x, y) = (at.x, at.y);
    match input {
        GestureInput::Start => Some(PointerGestureEvent::PanZoomStart { x, y, timestamp }),
        GestureInput::Pan(dx) => Some(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (dx, 0.0),
            scale_delta: 0.0,
            x,
            y,
            timestamp,
        }),
        GestureInput::Pinch(scale_delta) => Some(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, 0.0),
            scale_delta,
            x,
            y,
            timestamp,
        }),
        GestureInput::End => Some(PointerGestureEvent::PanZoomEnd { x, y, timestamp }),
        GestureInput::Rest
        | GestureInput::AxisPress
        | GestureInput::AxisMove(_)
        | GestureInput::AxisRelease => None,
    }
}

/// Dispatch `input` on `chart` without pumping (T1).
pub fn dispatch(harness: &mut Harness, chart: Rect, input: GestureInput) {
    if let Some(event) = gesture_event(input, chart, EventTimestamp::now()) {
        gesture(harness, event);
        return;
    }
    let (x, y) = axis_point(chart);
    match input {
        GestureInput::AxisPress => press_at(harness, true, x, y),
        GestureInput::AxisMove(offset) => move_pointer(harness, x, y + offset),
        GestureInput::AxisRelease => press_at(harness, false, x, y),
        GestureInput::Rest
        | GestureInput::Start
        | GestureInput::Pan(_)
        | GestureInput::Pinch(_)
        | GestureInput::End => {}
    }
}

/// The 120 Hz crosshair steps of T1 frame `frame`, two a frame. The first
/// second crosses the top row of charts left to right. The second skips one
/// back-and-forth of the sweep, so it crosses the bottom row right to left.
fn crosshair_steps(frame: u64) -> Range<u64> {
    let per_second = u64::from(GESTURE_HZ);
    let mut first = (frame - 1) * 2;
    if first >= per_second {
        first += 2 * per_second;
    }
    first..first + 2
}

fn sweep(harness: &mut Harness, region: Rect, hz: u32, steps: Range<u64>) {
    let sweep = GridSweep {
        region,
        rows: GRID_ROWS,
        hz,
    };
    for step in steps {
        let (x, y) = sweep.position(step);
        move_pointer(harness, x, y);
    }
}

/// Where B2's input goes, found after warm-up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputTargets {
    /// The six charts' union (the crosshair's region).
    pub region: Rect,
    /// The first chart (the gesture target).
    pub chart: Rect,
}

/// B2's six live feeds at B1's middle load, and the pages they wait for.
pub struct ManipulationFeeds {
    feeds: Vec<Arc<DenseFeed>>,
}

impl ManipulationFeeds {
    /// Six feeds at `Load::MID`.
    pub fn new(weights: &ReplicaWeights, counters: &Arc<WorkloadCounters>) -> Arc<Self> {
        let feeds = (0..CHARTS)
            .map(|_| {
                let feed = DenseFeed::new(weights, Arc::clone(counters));
                feed.begin_phase(Load::MID);
                feed
            })
            .collect();
        Arc::new(Self { feeds })
    }

    /// The feeds.
    pub fn feeds(&self) -> &[Arc<DenseFeed>] {
        &self.feeds
    }

    /// Land every waiting page together; how many landed.
    pub fn land_all(&self) -> usize {
        self.feeds
            .iter()
            .map(|feed| usize::from(feed.land_backfill()))
            .sum()
    }

    fn advance(&self, elapsed: Duration) {
        for feed in &self.feeds {
            feed.advance(elapsed);
        }
    }
}

impl LiveStimulus for ManipulationFeeds {
    fn period(&self) -> Duration {
        Duration::from_millis(1)
    }

    /// A step with no request waiting reads one flag per feed instead of
    /// the clock and every feed's backfill lock.
    fn step(&self, elapsed: Duration) {
        self.advance(elapsed);
        if !self.feeds.iter().any(|feed| feed.backfill_pending()) {
            return;
        }
        let now = Instant::now();
        let due = self.feeds.iter().any(|feed| {
            feed.backfill_requested_at()
                .is_some_and(|at| now.saturating_duration_since(at) >= BACKFILL_LATENCY)
        });
        if due {
            self.land_all();
        }
    }
}

/// B2.
pub struct ChartManipulationScene {
    config: SceneConfig,
    feeds: Arc<ManipulationFeeds>,
    view: Arc<ChartView>,
    counters: Arc<WorkloadCounters>,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    workload: WorkloadProbe,
    targets: Mutex<Option<InputTargets>>,
}

impl ChartManipulationScene {
    /// B2 for `config`.
    pub fn new(config: SceneConfig) -> Self {
        let counters = Arc::new(WorkloadCounters::default());
        Self {
            feeds: ManipulationFeeds::new(&config.weights, &counters),
            view: ChartView::new(START_VISIBLE),
            chrome: ChromeHandles::new(),
            probe: HarnessProbe::new(T1_FRAMES),
            workload: WorkloadProbe::new(CHARTS as u64, Arc::clone(&counters), T1_FRAMES),
            targets: Mutex::new(None),
            counters,
            config,
        }
    }

    /// The feeds.
    pub const fn feeds(&self) -> &Arc<ManipulationFeeds> {
        &self.feeds
    }

    /// The linked view.
    pub const fn view(&self) -> &Arc<ChartView> {
        &self.view
    }

    /// The T1 class of `frame`.
    pub fn t1_class(frame: u64) -> FramePopulation {
        if frame == 0 {
            FramePopulation::FirstFrame
        } else if CROSSHAIR_FRAMES.contains(&frame) {
            FramePopulation::Crosshair
        } else if BURST_FRAMES.contains(&frame) {
            FramePopulation::CrosshairBurst
        } else if frame == BACKFILL_FRAME {
            FramePopulation::BackfillLanding
        } else {
            step_class((frame - GESTURE_FIRST_FRAME) * 2)
        }
    }

    fn targets(&self) -> Option<InputTargets> {
        *self.targets.lock()
    }
}

impl Scene for ChartManipulationScene {
    fn name(&self) -> &'static str {
        SceneId::B2ChartManipulation.name()
    }

    fn size(&self) -> (f32, f32) {
        LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let charts = self
            .feeds
            .feeds()
            .iter()
            .enumerate()
            .map(|(index, feed)| {
                let chart = DenseChart::new(
                    Arc::clone(feed) as Arc<dyn ChartData>,
                    Arc::clone(&self.view),
                    Arc::clone(&self.counters),
                    self.config.weights.grid_lines,
                );
                if index == 0 { chart.compare() } else { chart }
            })
            .collect();
        dense_workspace(charts, &self.chrome)
    }

    fn tick(&self, frame: u64) {
        self.feeds.advance(frame_elapsed(frame));
        if frame == BACKFILL_FRAME {
            self.feeds.land_all();
        }
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        self.workload.after_warmup();
        let charts = bounds_of_all::<DenseChartElement>(harness);
        *self.targets.lock() = charts.first().copied().map(|chart| InputTargets {
            region: charts.iter().fold(chart, |all, bounds| all.union(bounds)),
            chart,
        });
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
        self.workload.before_frame();
        let Some(targets) = self.targets() else {
            return;
        };
        if CROSSHAIR_FRAMES.contains(&frame) {
            sweep(harness, targets.region, GESTURE_HZ, crosshair_steps(frame));
        } else if BURST_FRAMES.contains(&frame) {
            let local = frame - *BURST_FRAMES.start();
            let from = if local == 0 {
                0
            } else {
                due(frame_elapsed(local - 1), BURST_HZ)
            };
            let to = due(frame_elapsed(local), BURST_HZ);
            sweep(harness, targets.region, BURST_HZ, from..to);
        } else if frame >= GESTURE_FIRST_FRAME {
            let first = (frame - GESTURE_FIRST_FRAME) * 2;
            for step in first..first + 2 {
                dispatch(harness, targets.chart, gesture_input(step));
            }
        }
    }
}

impl CanaryScene for ChartManipulationScene {
    fn id(&self) -> SceneId {
        SceneId::B2ChartManipulation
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
                .map_or(FramePopulation::Pan, T3Script::class),
            Tier::T1 | Tier::T1Cold | Tier::T2 => Self::t1_class(frame),
        }
    }

    fn readings(&self) -> ReplicaReadings {
        let mut readings = self.probe.readings();
        readings.workload = Metric::Measured(self.workload.readings());
        readings
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &B2_SCRIPTS
    }

    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        vec![Arc::clone(&self.feeds) as Arc<dyn LiveStimulus>]
    }

    fn pointer_region(&self) -> Option<Rect> {
        self.targets().map(|targets| targets.region)
    }

    fn gesture_target(&self) -> Option<Rect> {
        self.targets().map(|targets| targets.chart)
    }

    fn feed_publish_stamps(&self) -> Vec<u64> {
        let mut stamps: Vec<u64> = self
            .feeds
            .feeds()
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
    fn the_t1_classes_follow_the_script() {
        let classes: Vec<FramePopulation> = (0..T1_FRAMES)
            .map(ChartManipulationScene::t1_class)
            .collect();
        let count = |class| classes.iter().filter(|c| **c == class).count();
        assert_eq!(count(FramePopulation::FirstFrame), 1);
        assert_eq!(count(FramePopulation::Crosshair), 120);
        assert_eq!(count(FramePopulation::CrosshairBurst), 60);
        assert_eq!(count(FramePopulation::Pan), 182);
        assert_eq!(count(FramePopulation::PanMomentum), 60);
        assert_eq!(count(FramePopulation::Pinch), 119);
        assert_eq!(count(FramePopulation::AxisDrag), 61);
        assert_eq!(count(FramePopulation::BackfillLanding), 1);
        assert_eq!(count(FramePopulation::LiveTick), 62);
        assert_eq!(classes[581], FramePopulation::BackfillLanding);
        assert_eq!(BACKFILL_FRAME, 581);
    }

    #[test]
    fn the_t1_crosshair_at_120_hz_crosses_one_row_then_the_other() {
        let sweep = GridSweep {
            region: Rect::from_xywh(0.0, 0.0, 600.0, 400.0),
            rows: GRID_ROWS,
            hz: GESTURE_HZ,
        };
        let points: Vec<(f32, f32)> = CROSSHAIR_FRAMES
            .flat_map(crosshair_steps)
            .map(|step| sweep.position(step))
            .collect();
        assert_eq!(points.len(), 240, "two steps in each of 120 frames");
        let on_row = |y: f32| points.iter().filter(|point| point.1 == y).count();
        assert_eq!(
            (on_row(100.0), on_row(300.0)),
            (120, 120),
            "a second on each row's middle"
        );
        assert_eq!(points[0], (8.0, 100.0), "the top row from its left end");
        assert_eq!(
            points[120],
            (592.0, 300.0),
            "the bottom row from its right end"
        );
        assert_eq!(points[239].1, 300.0);
    }

    #[test]
    fn every_gesture_starts_before_it_updates_and_ends_before_the_axis_drag() {
        let mut open = false;
        for step in 0..CYCLE_STEPS {
            match gesture_input(step) {
                GestureInput::Start => {
                    assert!(!open, "step {step}");
                    open = true;
                }
                GestureInput::Pan(_) | GestureInput::Pinch(_) => assert!(open, "step {step}"),
                GestureInput::End => {
                    assert!(open, "step {step}");
                    open = false;
                }
                GestureInput::AxisPress | GestureInput::AxisMove(_) | GestureInput::AxisRelease => {
                    assert!(!open, "step {step}");
                }
                GestureInput::Rest => {}
            }
        }
        assert!(!open);
    }

    #[test]
    fn the_pinch_goes_80_to_2000_and_back_within_one_second() {
        let mut scale = 1.0_f64;
        let mut visible = Vec::new();
        for step in 0..CYCLE_STEPS {
            if let GestureInput::Pinch(delta) = gesture_input(step) {
                scale *= 1.0 + f64::from(delta);
                visible.push((START_VISIBLE as f64 / scale).round() as usize);
            }
        }
        assert_eq!(visible.len(), 236);
        assert_eq!(visible[57], 80, "the setup ends at 80 bars");
        assert_eq!(visible[117], 2_000, "out");
        assert_eq!(visible[177], 80, "and back, 120 updates: 1 s at 120 Hz");
        assert_eq!(visible[235], START_VISIBLE);
    }

    #[test]
    fn the_axis_drag_goes_down_60_points_and_back() {
        assert_eq!(gesture_input(599), GestureInput::AxisPress);
        assert_eq!(gesture_input(659), GestureInput::AxisMove(60.0));
        assert_eq!(gesture_input(719), GestureInput::AxisMove(0.0));
        assert_eq!(gesture_input(720), GestureInput::AxisRelease);
        assert_eq!(gesture_input(721 + CYCLE_STEPS), GestureInput::Start);
    }

    #[test]
    fn the_landing_frame_lands_every_waiting_page() {
        let scene = ChartManipulationScene::new(SceneConfig::t1(ReplicaWeights::default()));
        for feed in scene.feeds().feeds() {
            feed.request_backfill();
        }
        scene.tick(BACKFILL_FRAME - 1);
        assert!(
            scene
                .feeds()
                .feeds()
                .iter()
                .all(|feed| feed.backfill_pending())
        );
        scene.tick(BACKFILL_FRAME);
        assert!(
            scene
                .feeds()
                .feeds()
                .iter()
                .all(|feed| !feed.backfill_pending())
        );
    }

    #[test]
    fn the_t3_stimulus_lands_the_pages_together_after_the_latency() {
        let counters = Arc::new(WorkloadCounters::default());
        let feeds = ManipulationFeeds::new(&ReplicaWeights::default(), &counters);
        for feed in feeds.feeds() {
            feed.request_backfill();
        }
        feeds.step(Duration::from_millis(1));
        assert!(feeds.feeds().iter().all(|feed| feed.backfill_pending()));
        std::thread::sleep(BACKFILL_LATENCY);
        feeds.step(Duration::from_millis(100));
        assert!(feeds.feeds().iter().all(|feed| !feed.backfill_pending()));
        assert_eq!(crate::workload::read(&counters.landings), CHARTS as u64);
    }

    #[test]
    fn a_t3_step_with_no_request_waiting_takes_no_backfill_lock() {
        let counters = Arc::new(WorkloadCounters::default());
        let feeds = ManipulationFeeds::new(&ReplicaWeights::default(), &counters);
        let held: Vec<_> = feeds
            .feeds()
            .iter()
            .map(|feed| feed.hold_backfill())
            .collect();
        let (sender, done) = std::sync::mpsc::channel();
        let stepper = {
            let feeds = Arc::clone(&feeds);
            std::thread::spawn(move || {
                feeds.step(Duration::from_millis(1));
                let _ = sender.send(());
            })
        };
        let answered = done.recv_timeout(Duration::from_secs(5));
        drop(held);
        stepper.join().expect("the stepper");
        assert_eq!(answered, Ok(()), "the step waited on a backfill lock");
    }
}
