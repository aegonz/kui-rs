//! RS-02 `replica_replay`: replay and scrub at 1x, 4x and 16x on the RS-01 chart.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui::component::{AnyView, BuildContext, DirtyFlags, Element, LayoutCtx, Lifecycle, View};
use kui::frame::{Activity, ControlFlow, FrameInfo, Lane};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::render::RenderContext;
use kui::scheduler::FrameRegistration;
use kui::style::{Color, Stroke, TextStyle};
use kui::{LayoutModifiers, VStack};
use kui_perf_harness::Scene;
use kui_test::Harness;
use parking_lot::Mutex;

use crate::census::bounds_of_first;
use crate::chart::{ReplicaChart, ReplicaChartElement};
use crate::chrome::{self, ChromeHandles};
use crate::feed::{ChartFeed, FeedConfig};
use crate::probe::{HarnessProbe, ReplicaReadings, move_pointer};
use crate::scene::{CanaryScene, FramePopulation, SceneConfig, SceneId, T3Script, Tier};

/// Playhead scroll at 1x, pixels per second.
pub const PIXELS_PER_SECOND_1X: u64 = 15;
/// Scrub strip height.
pub const TRACK_HEIGHT: f32 = 48.0;
/// T1 frames.
pub const T1_FRAMES: u64 = 381;
/// Frames the full-relayout reading covers.
pub const RELAYOUT_WINDOW: u64 = 360;
/// The readout ticker's life before its auto-stop condition ends it (STATE-14).
pub const READOUT_WINDOW: Duration = Duration::from_millis(1_500);

const RS02_SCRIPTS: [T3Script; 3] = [
    T3Script::Replay { speed: 1 },
    T3Script::Replay { speed: 4 },
    T3Script::Replay { speed: 16 },
];

/// Replay playhead: speed, pause, and the whole-pixel scroll it produces.
pub struct ReplayClock {
    speed: AtomicU32,
    paused: AtomicBool,
    offset_milli_px: AtomicU64,
    last_elapsed_ns: AtomicU64,
}

impl ReplayClock {
    /// A running clock at `speed`.
    pub fn new(speed: u32) -> Arc<Self> {
        Arc::new(Self {
            speed: AtomicU32::new(speed),
            paused: AtomicBool::new(false),
            offset_milli_px: AtomicU64::new(0),
            last_elapsed_ns: AtomicU64::new(0),
        })
    }

    /// Set the playback multiplier.
    pub fn set_speed(&self, speed: u32) {
        self.speed.store(speed, Ordering::Release);
    }

    /// Pause or resume.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    /// Advance by the time since the previous tick; returns the scroll.
    pub fn on_tick(&self, elapsed: Duration) -> u32 {
        let now_ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let previous = self.last_elapsed_ns.swap(now_ns, Ordering::AcqRel);
        if !self.paused.load(Ordering::Acquire) {
            let speed = u64::from(self.speed.load(Ordering::Acquire));
            let advance = now_ns
                .saturating_sub(previous)
                .saturating_mul(speed)
                .saturating_mul(PIXELS_PER_SECOND_1X)
                / 1_000_000;
            self.offset_milli_px.fetch_add(advance, Ordering::AcqRel);
        }
        self.scroll_px()
    }

    /// Whole-pixel scroll.
    pub fn scroll_px(&self) -> u32 {
        u32::try_from(self.offset_milli_px.load(Ordering::Acquire) / 1_000).unwrap_or(u32::MAX)
    }
}

/// The scrub strip that owns client-app's three replay tickers.
#[derive(Clone)]
pub struct ReplayTrack {
    clock: Arc<ReplayClock>,
    feed: Arc<ChartFeed>,
}

impl ReplayTrack {
    /// A track driving `feed`'s scroll from `clock`.
    pub const fn new(clock: Arc<ReplayClock>, feed: Arc<ChartFeed>) -> Self {
        Self { clock, feed }
    }
}

impl View for ReplayTrack {
    type Element = ReplayTrackElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ReplayTrackElement {
            id: ElementId::new(),
            clock: Arc::clone(&self.clock),
            feed: Arc::clone(&self.feed),
            registrations: Vec::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

/// Element of [`ReplayTrack`].
pub struct ReplayTrackElement {
    id: ElementId,
    clock: Arc<ReplayClock>,
    feed: Arc<ChartFeed>,
    registrations: Vec<FrameRegistration>,
    dirty: DirtyFlags,
}

impl ReplayTrackElement {
    /// Frame registrations made at mount.
    pub fn registration_count(&self) -> usize {
        self.registrations.len()
    }
}

impl Element for ReplayTrackElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            0.0
        };
        constraints.constrain(Size::new(width, TRACK_HEIGHT))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        paint_scrub(ctx, size, self.clock.scroll_px());
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Lifecycle for ReplayTrackElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        if ctx.dirty_registry().is_none() {
            return;
        }
        // Playhead: an endless Paint registration on the track. Elapsed time
        // is measured from its first firing, as the ticker's lazy epoch was.
        let (clock, feed) = (Arc::clone(&self.clock), Arc::clone(&self.feed));
        let mut epoch: Option<Instant> = None;
        self.registrations.push(
            ctx.on_frame(Lane::Paint, Activity::Essential, move |info: &FrameInfo| {
                let start = *epoch.get_or_insert(info.begin);
                feed.set_scroll_px(clock.on_tick(info.begin.saturating_duration_since(start)));
                ControlFlow::Continue
            })
            .endless(),
        );
        // Accessibility: rebuilds the track at most every 100 ms. client-app
        // registers it on the default (layout) lane (PERF-06, its
        // track_accessibility.rs:41-54). The replica names Rebuild, the lane
        // its work needs, so it forces no full relayout. The client-app site
        // moves at the V6 codemod.
        self.registrations.push(
            ctx.on_frame(Lane::Rebuild, Activity::Essential, |info: &FrameInfo| {
                ControlFlow::WaitUntil(info.begin + Duration::from_millis(100))
            })
            .endless(),
        );
        // Readout: client-app's auto-stop predicate `now < until` stops the
        // flash on its first firing (STATE-14). The replica keeps the author's
        // polarity (true = stop), so RS-02 still reproduces client-app's
        // readout. The fix is client-app's, at the V6 codemod.
        // CODEMOD-REVIEW(STATE-14): auto-stop polarity kept (true = stop).
        let until = Instant::now() + READOUT_WINDOW;
        self.registrations.push(ctx.on_frame(
            Lane::Paint,
            Activity::Essential,
            move |info: &FrameInfo| {
                if info.now < until {
                    ControlFlow::Break
                } else {
                    ControlFlow::Continue
                }
            },
        ));
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.registrations.clear();
    }
}

fn paint_scrub(ctx: &mut RenderContext, size: Size, scroll_px: u32) {
    ctx.fill_rect(Rect::new(Point::ZERO, size), Color::rgb(0x14, 0x1b, 0x26));
    let ticks = 400_usize;
    let step = (size.width / ticks as f32).max(0.5);
    for index in 0..ticks {
        let height = 6.0 + ((index * 13) % 30) as f32;
        let x = index as f32 * step;
        let color = if (index * 7) % 3 == 0 {
            Color::rgb(0xf3, 0x8b, 0xa8)
        } else {
            Color::rgb(0xa6, 0xe3, 0xa1)
        };
        ctx.draw_line(
            Point::new(x, size.height - height),
            Point::new(x, size.height),
            Stroke::new(color, 1.0),
        );
    }
    let playhead = (scroll_px as f32).rem_euclid(size.width.max(1.0));
    ctx.draw_line(
        Point::new(playhead, 0.0),
        Point::new(playhead, size.height),
        Stroke::new(Color::rgb(0xf9, 0xe2, 0xaf), 2.0),
    );
    ctx.draw_text(
        &format!("replay +{scroll_px}px"),
        Point::new(playhead + 4.0, 2.0),
        &TextStyle::new()
            .font_size(11.0)
            .color(Color::rgb(0xf9, 0xe2, 0xaf)),
    );
}

/// RS-02.
pub struct ReplayScene {
    config: SceneConfig,
    feed: Arc<ChartFeed>,
    clock: Arc<ReplayClock>,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    chart_bounds: Mutex<Option<Rect>>,
}

impl ReplayScene {
    /// RS-02 for `config` (T3 speed from its script).
    pub fn new(config: SceneConfig) -> Self {
        let speed = match config.script {
            Some(T3Script::Replay { speed }) => speed,
            _ => 1,
        };
        Self {
            feed: ChartFeed::new(&config.weights, FeedConfig::STILL),
            clock: ReplayClock::new(speed),
            chrome: ChromeHandles::new(),
            probe: HarnessProbe::new(RELAYOUT_WINDOW),
            chart_bounds: Mutex::new(None),
            config,
        }
    }

    /// The T1 class of `frame`.
    pub const fn t1_class(frame: u64) -> FramePopulation {
        if frame < RELAYOUT_WINDOW {
            FramePopulation::Replay
        } else {
            FramePopulation::Paused
        }
    }
}

impl Scene for ReplayScene {
    fn name(&self) -> &'static str {
        SceneId::Rs02.name()
    }

    fn size(&self) -> (f32, f32) {
        super::rs01_charts_live::LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let chart = ReplicaChart::new(Arc::clone(&self.feed), &self.config.weights).fill_height();
        let track = ReplayTrack::new(Arc::clone(&self.clock), Arc::clone(&self.feed));
        chrome::workspace(
            Box::new(VStack::new((chart, track)).spacing(4.0)),
            &self.chrome,
            &self.config.weights,
        )
    }

    fn tick(&self, frame: u64) {
        match frame {
            0..=119 => self.clock.set_speed(1),
            120..=239 => self.clock.set_speed(4),
            240..=359 => self.clock.set_speed(16),
            _ => self.clock.set_paused(true),
        }
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        *self.chart_bounds.lock() = bounds_of_first::<ReplicaChartElement>(harness);
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
        let bounds = *self.chart_bounds.lock();
        if let Some(bounds) = bounds {
            let fraction = (frame % 180) as f32 / 180.0;
            move_pointer(
                harness,
                bounds.origin.x + 8.0 + fraction * (bounds.size.width - 16.0).max(1.0),
                bounds.origin.y + bounds.size.height * 0.4,
            );
        }
    }
}

impl CanaryScene for ReplayScene {
    fn id(&self) -> SceneId {
        SceneId::Rs02
    }

    fn config(&self) -> &SceneConfig {
        &self.config
    }

    fn frames(&self) -> u64 {
        T1_FRAMES
    }

    fn frame_class(&self, frame: u64) -> FramePopulation {
        if self.config.tier == Tier::T3 {
            FramePopulation::Replay
        } else {
            Self::t1_class(frame)
        }
    }

    fn readings(&self) -> ReplicaReadings {
        self.probe.readings()
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &RS02_SCRIPTS
    }

    fn pointer_region(&self) -> Option<Rect> {
        *self.chart_bounds.lock()
    }
}

#[cfg(test)]
mod tests {
    use kui_test::Harness;

    use super::*;
    use crate::census::find_first;
    use crate::weights::ReplicaWeights;

    #[test]
    fn the_clock_scrolls_15_px_per_second_at_1x_and_stops_when_paused() {
        let clock = ReplayClock::new(1);
        assert_eq!(clock.on_tick(Duration::from_secs(1)), 15);
        clock.set_speed(16);
        assert_eq!(clock.on_tick(Duration::from_secs(2)), 15 + 240);
        clock.set_paused(true);
        assert_eq!(clock.on_tick(Duration::from_secs(3)), 255);
    }

    #[test]
    fn the_track_registers_playback_accessibility_and_readout_tickers() {
        let weights = ReplicaWeights::default();
        let feed = ChartFeed::new(&weights, FeedConfig::STILL);
        let track = ReplayTrack::new(ReplayClock::new(1), feed);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(800.0, 100.0)
            .build(move || Box::new(track.clone()));
        harness.pump();
        let root = harness.container_mut().reconciler().root().expect("root");
        let node = find_first::<ReplayTrackElement>(root).expect("track element");
        let track = node
            .as_any()
            .downcast_ref::<ReplayTrackElement>()
            .expect("downcast");
        assert_eq!(track.registration_count(), 3);
    }

    /// F-1: the readout's auto-stop predicate (client-app's `now < until`)
    /// reads the frame's start, not its slot's. A frame whose slot began
    /// before `until` but whose work starts after it sees the window over,
    /// so the predicate is false; with the author's polarity kept (true =
    /// stop, STATE-14), the registration keeps firing.
    #[test]
    fn the_readout_reads_its_window_at_the_frame_start() {
        use kui::frame::{FOREGROUND, FrameKind, SlotIndex};

        let weights = ReplicaWeights::default();
        let feed = ChartFeed::new(&weights, FeedConfig::STILL);
        let track = ReplayTrack::new(ReplayClock::new(1), feed);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(800.0, 100.0)
            .build(move || Box::new(track.clone()));
        // The pump mounts the track, which sets `until` from the wall clock;
        // its registrations first fire in the next frame.
        let mounting = Instant::now();
        harness.pump();
        let mounted = Instant::now();
        let period = Duration::from_millis(8);
        let begin = mounting + READOUT_WINDOW - Duration::from_millis(3);
        let fired = harness.scheduler().fire(
            &FrameInfo {
                slot: SlotIndex(1),
                begin,
                now: mounted + READOUT_WINDOW,
                target: begin + period,
                deadline: begin + period,
                period,
                native_period: period,
                kind: FrameKind::Animation,
            },
            &FOREGROUND,
        );
        harness.scheduler().recycle(fired);
        let root = harness.container_mut().reconciler().root().expect("root");
        let node = find_first::<ReplayTrackElement>(root).expect("track element");
        let track = node
            .as_any()
            .downcast_ref::<ReplayTrackElement>()
            .expect("downcast");
        assert!(
            track.registrations[2].is_active(),
            "the frame started after `until`: the predicate `now < until` is false"
        );
    }

    #[test]
    fn the_t1_script_measures_360_replay_frames_then_pauses() {
        let replay =
            (0..T1_FRAMES).filter(|frame| ReplayScene::t1_class(*frame) == FramePopulation::Replay);
        assert_eq!(replay.count(), 360);
        assert_eq!(ReplayScene::t1_class(360), FramePopulation::Paused);
    }
}
