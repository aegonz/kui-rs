//! RS-01 `replica_charts_live`: client-app's Charts tab with live ticks and a crosshair.

use std::sync::Arc;

use kui::component::AnyView;
use kui::layout::Rect;
use kui_perf_harness::Scene;
use kui_test::Harness;
use parking_lot::Mutex;

use crate::census::bounds_of_first;
use crate::chart::{ReplicaChart, ReplicaChartElement};
use crate::chrome::{self, ChromeHandles};
use crate::feed::{self, ChartFeed, FeedConfig};
use crate::probe::{HarnessProbe, ReplicaReadings, move_pointer};
use crate::scene::{
    CanaryScene, FramePopulation, LiveStimulus, SceneConfig, SceneId, T3Script, Tier, frame_elapsed,
};

/// Logical size of the owner's 3024x1964 panel at scale 2.
pub const LOGICAL_SIZE: (f32, f32) = (1512.0, 982.0);
/// T1 frames of live ticks without input.
pub const T1_LIVE_FRAMES: u64 = 120;
/// T1 frames.
pub const T1_FRAMES: u64 = 600;
/// T2 frames.
pub const T2_FRAMES: u64 = 421;

const RS01_SCRIPTS: [T3Script; 3] = [
    T3Script::LiveTicks,
    T3Script::Crosshair { hz: 120 },
    T3Script::Crosshair { hz: 1000 },
];

/// Whether the 4 Hz mock publishes during offscreen `frame`.
pub fn mock_published_at(frame: u64) -> bool {
    let before = if frame == 0 {
        0
    } else {
        feed::due(frame_elapsed(frame - 1), FeedConfig::LIVE.mock_hz)
    };
    feed::due(frame_elapsed(frame), FeedConfig::LIVE.mock_hz) > before
}

/// RS-01.
pub struct ChartsLiveScene {
    config: SceneConfig,
    feed: Arc<ChartFeed>,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    chart_bounds: Mutex<Option<Rect>>,
}

impl ChartsLiveScene {
    /// RS-01 for `config`; T2 publishes by hand per frame class.
    pub fn new(config: SceneConfig) -> Self {
        let feed_config = if config.tier == Tier::T2 {
            FeedConfig::STILL
        } else {
            FeedConfig::LIVE
        };
        Self {
            feed: ChartFeed::new(&config.weights, feed_config),
            chrome: ChromeHandles::new(),
            probe: HarnessProbe::new(T1_FRAMES),
            chart_bounds: Mutex::new(None),
            config,
        }
    }

    /// The chart's feed.
    pub const fn feed(&self) -> &Arc<ChartFeed> {
        &self.feed
    }

    /// The T1 class of `frame`.
    pub fn t1_class(frame: u64) -> FramePopulation {
        if frame < T1_LIVE_FRAMES {
            FramePopulation::LiveTick
        } else if frame > T1_LIVE_FRAMES && mock_published_at(frame - 1) {
            FramePopulation::Population
        } else {
            FramePopulation::Crosshair
        }
    }

    /// The T2 class of `frame`.
    pub const fn t2_class(frame: u64) -> FramePopulation {
        match frame {
            0 => FramePopulation::FirstFrame,
            1..=120 => FramePopulation::FullDamage,
            121..=240 => FramePopulation::Crosshair,
            241..=360 => FramePopulation::Empty,
            _ if (frame - 361).is_multiple_of(2) => FramePopulation::SectionChange,
            _ => FramePopulation::Population,
        }
    }

    fn sweep(&self, harness: &mut Harness, frame: u64) {
        let bounds = *self.chart_bounds.lock();
        let Some(bounds) = bounds else {
            return;
        };
        let fraction = (frame % 240) as f32 / 240.0;
        move_pointer(
            harness,
            bounds.origin.x + 8.0 + fraction * (bounds.size.width - 16.0).max(1.0),
            bounds.origin.y + bounds.size.height * 0.5 + (frame % 7) as f32,
        );
    }
}

impl Scene for ChartsLiveScene {
    fn name(&self) -> &'static str {
        SceneId::Rs01.name()
    }

    fn size(&self) -> (f32, f32) {
        LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let chart = ReplicaChart::new(Arc::clone(&self.feed), &self.config.weights);
        chrome::workspace(Box::new(chart), &self.chrome, &self.config.weights)
    }

    fn tick(&self, frame: u64) {
        if self.config.tier == Tier::T2 {
            match Self::t2_class(frame) {
                FramePopulation::FirstFrame | FramePopulation::FullDamage => {
                    self.feed.publish_tick()
                }
                FramePopulation::SectionChange => self.feed.publish_mock(),
                _ => {}
            }
        } else {
            self.feed.advance_to(frame_elapsed(frame));
        }
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        *self.chart_bounds.lock() = bounds_of_first::<ReplicaChartElement>(harness);
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
        if matches!(
            self.frame_class(frame),
            FramePopulation::Crosshair | FramePopulation::Population
        ) {
            self.sweep(harness, frame);
        }
    }
}

impl CanaryScene for ChartsLiveScene {
    fn id(&self) -> SceneId {
        SceneId::Rs01
    }

    fn config(&self) -> &SceneConfig {
        &self.config
    }

    fn frames(&self) -> u64 {
        if self.config.tier == Tier::T2 {
            T2_FRAMES
        } else {
            T1_FRAMES
        }
    }

    fn frame_class(&self, frame: u64) -> FramePopulation {
        match self.config.tier {
            Tier::T2 => Self::t2_class(frame),
            Tier::T3 => self
                .config
                .script
                .map_or(FramePopulation::LiveTick, T3Script::class),
            Tier::T1 | Tier::T1Cold => Self::t1_class(frame),
        }
    }

    fn readings(&self) -> ReplicaReadings {
        self.probe.readings()
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &RS01_SCRIPTS
    }

    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        vec![Arc::clone(&self.feed) as Arc<dyn LiveStimulus>]
    }

    fn pointer_region(&self) -> Option<Rect> {
        *self.chart_bounds.lock()
    }

    fn feed_publish_stamps(&self) -> Vec<u64> {
        self.feed.publish_stamps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_t1_script_has_live_crosshair_and_population_frames() {
        let classes: Vec<FramePopulation> = (0..T1_FRAMES).map(ChartsLiveScene::t1_class).collect();
        let count = |class| classes.iter().filter(|c| **c == class).count();
        assert_eq!(count(FramePopulation::LiveTick), 120);
        let populations = count(FramePopulation::Population);
        assert!(
            (25..=40).contains(&populations),
            "a 4 Hz mock over 8 s: {populations}"
        );
        assert_eq!(count(FramePopulation::Crosshair) + populations, 480);
    }

    #[test]
    fn the_t2_script_covers_every_frame_class() {
        let classes: Vec<FramePopulation> = (0..T2_FRAMES).map(ChartsLiveScene::t2_class).collect();
        for class in [
            FramePopulation::FirstFrame,
            FramePopulation::FullDamage,
            FramePopulation::Crosshair,
            FramePopulation::Empty,
            FramePopulation::SectionChange,
            FramePopulation::Population,
        ] {
            assert!(classes.contains(&class), "{class:?}");
        }
        assert_eq!(
            classes
                .iter()
                .filter(|c| **c == FramePopulation::Population)
                .count(),
            30
        );
    }

    #[test]
    fn the_mock_publishes_four_times_a_second_of_virtual_time() {
        let publishes = (0..60).filter(|frame| mock_published_at(*frame)).count();
        assert_eq!(publishes, 4);
    }
}
