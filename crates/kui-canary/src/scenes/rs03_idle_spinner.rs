//! RS-03 `replica_idle_spinner`: the search spinner, idle windows, sparse feeds, idle→active.

use std::sync::Arc;

use kui::component::AnyView;
use kui::composites::PulseOpacity;
use kui::layout::Rect;
use kui::style::Color;
use kui::{
    AutoFocus, CanvasView, DynView, Empty, HStack, LayoutModifiers, Reactive, ReactiveContext,
    RectView, TextField, VStack,
};
use kui_perf_harness::Scene;
use kui_test::Harness;
use parking_lot::Mutex;

use crate::census::bounds_of_first;
use crate::chart::paint::paint_static_panel;
use crate::chart::{ReplicaChart, ReplicaChartElement};
use crate::chrome::{self, ChromeHandles};
use crate::feed::{ChartFeed, FeedConfig};
use crate::probe::{HarnessProbe, ReplicaReadings};
use crate::scene::{
    CanaryScene, FramePopulation, LiveStimulus, SceneConfig, SceneId, T3Script, frame_elapsed,
};

/// T1 frames.
pub const T1_FRAMES: u64 = 120;

const RS03_SCRIPTS: [T3Script; 6] = [
    T3Script::Spinner,
    T3Script::StaticIdle,
    T3Script::InactivePulseCaret,
    T3Script::SparseFeedSoak { hz: 30 },
    T3Script::SparseFeedSoak { hz: 10 },
    T3Script::IdleToActive { trials: 50 },
];

/// Which RS-03 workload a scene instance carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleVariant {
    /// The search spinner visible, nothing else animating (AT-12, STATE-13).
    Spinner,
    /// Nothing animating (AT-10 static).
    Static,
    /// PulseOpacity plus a focused caret; the runner deactivates the window (AT-10, PERF-04).
    PulseCaret,
    /// A sparse feed on the chart (AT-11 soak, HOST-15).
    SparseFeed {
        /// Feed rate.
        hz: u32,
    },
    /// Idle, then pointer trials over the chart (AT-11).
    IdleToActive,
}

impl IdleVariant {
    /// The variant a script needs (T1: the spinner).
    pub const fn for_script(script: Option<T3Script>) -> Self {
        match script {
            Some(T3Script::StaticIdle) => Self::Static,
            Some(T3Script::InactivePulseCaret) => Self::PulseCaret,
            Some(T3Script::SparseFeedSoak { hz }) => Self::SparseFeed { hz },
            Some(T3Script::IdleToActive { .. }) => Self::IdleToActive,
            _ => Self::Spinner,
        }
    }
}

/// RS-03.
pub struct IdleSpinnerScene {
    config: SceneConfig,
    variant: IdleVariant,
    feed: Arc<ChartFeed>,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    chart_bounds: Mutex<Option<Rect>>,
}

impl IdleSpinnerScene {
    /// RS-03 for `config`.
    pub fn new(config: SceneConfig) -> Self {
        let variant = IdleVariant::for_script(config.script);
        let feed_config = match variant {
            IdleVariant::SparseFeed { hz } => FeedConfig::sparse(hz),
            _ => FeedConfig::STILL,
        };
        let chrome = ChromeHandles::new();
        chrome.search_pending.set(variant == IdleVariant::Spinner);
        Self {
            feed: ChartFeed::new(&config.weights, feed_config),
            variant,
            chrome,
            probe: HarnessProbe::new(T1_FRAMES),
            chart_bounds: Mutex::new(None),
            config,
        }
    }

    /// The variant.
    pub const fn variant(&self) -> IdleVariant {
        self.variant
    }
}

fn static_dashboard() -> impl kui::component::View + use<> {
    let panels: Vec<Box<dyn AnyView>> = (1..=4_u64)
        .map(|seed| {
            Box::new(
                CanvasView::new(move |ctx, size| paint_static_panel(ctx, size, seed))
                    .fill_width()
                    .frame_height(220.0),
            ) as Box<dyn AnyView>
        })
        .collect();
    HStack::new(panels).spacing(4.0)
}

fn pulse_and_caret() -> Box<dyn AnyView> {
    let note = Reactive::scope(|ctx: &mut ReactiveContext<'_>| {
        let value = ctx.state(0, String::new);
        AutoFocus::new(TextField::new(value).placeholder("Order note"), true)
    });
    Box::new(
        HStack::new((
            PulseOpacity::new(
                RectView::new()
                    .fill(Color::rgb(0xa6, 0xe3, 0xa1))
                    .size(10.0, 10.0),
            ),
            note.frame_width(240.0),
        ))
        .spacing(8.0)
        .padding(6.0),
    )
}

impl Scene for IdleSpinnerScene {
    fn name(&self) -> &'static str {
        SceneId::Rs03.name()
    }

    fn size(&self) -> (f32, f32) {
        super::rs01_charts_live::LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let chart = ReplicaChart::new(Arc::clone(&self.feed), &self.config.weights)
            .fill_width()
            .frame_height(420.0);
        let extras: Box<dyn AnyView> = if self.variant == IdleVariant::PulseCaret {
            pulse_and_caret()
        } else {
            Box::new(Empty)
        };
        let center = VStack::new((chart, static_dashboard(), DynView::new(extras))).spacing(4.0);
        chrome::workspace(Box::new(center), &self.chrome, &self.config.weights)
    }

    fn tick(&self, frame: u64) {
        self.feed.advance_to(frame_elapsed(frame));
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        *self.chart_bounds.lock() = bounds_of_first::<ReplicaChartElement>(harness);
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
    }
}

impl CanaryScene for IdleSpinnerScene {
    fn id(&self) -> SceneId {
        SceneId::Rs03
    }

    fn config(&self) -> &SceneConfig {
        &self.config
    }

    fn frames(&self) -> u64 {
        T1_FRAMES
    }

    fn frame_class(&self, _frame: u64) -> FramePopulation {
        self.config
            .script
            .map_or(FramePopulation::Idle, T3Script::class)
    }

    fn readings(&self) -> ReplicaReadings {
        self.probe.readings()
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &RS03_SCRIPTS
    }

    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        if matches!(self.variant, IdleVariant::SparseFeed { .. }) {
            vec![Arc::clone(&self.feed) as Arc<dyn LiveStimulus>]
        } else {
            Vec::new()
        }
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
    use kui::composites::{PulseOpacityElement, SpinnerElement};
    use kui_test::Harness;

    use super::*;
    use crate::census::contains;
    use crate::scene::Tier;
    use crate::weights::ReplicaWeights;

    fn mounted(script: Option<T3Script>) -> Harness {
        let config = SceneConfig {
            tier: if script.is_some() { Tier::T3 } else { Tier::T1 },
            script,
            weights: ReplicaWeights::default(),
        };
        let scene = Arc::new(IdleSpinnerScene::new(config));
        let (width, height) = scene.size();
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(width, height)
            .build(move || scene.root_blueprint());
        harness.pump_until_idle();
        harness
    }

    #[test]
    fn scripts_map_to_their_variants() {
        assert_eq!(IdleVariant::for_script(None), IdleVariant::Spinner);
        assert_eq!(
            IdleVariant::for_script(Some(T3Script::StaticIdle)),
            IdleVariant::Static
        );
        assert_eq!(
            IdleVariant::for_script(Some(T3Script::SparseFeedSoak { hz: 30 })),
            IdleVariant::SparseFeed { hz: 30 }
        );
    }

    #[test]
    fn the_spinner_variant_shows_the_search_spinner() {
        let mut harness = mounted(Some(T3Script::Spinner));
        assert!(contains::<SpinnerElement>(&mut harness));
    }

    #[test]
    fn the_static_variant_mounts_no_animation() {
        let mut harness = mounted(Some(T3Script::StaticIdle));
        assert!(!contains::<SpinnerElement>(&mut harness));
        assert!(!contains::<PulseOpacityElement>(&mut harness));
    }

    #[test]
    fn the_pulse_caret_variant_mounts_the_pulse_and_a_field() {
        let mut harness = mounted(Some(T3Script::InactivePulseCaret));
        assert!(contains::<PulseOpacityElement>(&mut harness));
    }
}
