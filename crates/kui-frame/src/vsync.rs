//! Vsync sources: the BeginFrame trait, source selection ([`select_source`],
//! [`fallback_after`]), the deadline-grid fallback, the native-rate follower
//! ([`rate`]) and the macOS display links (`macos`).
//!
//! The grid (`next += T`) serves hidden windows, tests and platforms without
//! a display link. It is passive: whoever drives it (the process link
//! thread, `link_thread`) calls `poll` at its `next_deadline`. The macOS
//! display links are in `vsync::macos` (`ViewDisplayLink`, and the shared
//! `CvDisplayLink` fallback); [`select_source`] picks one per window.

use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "testing")]
mod scripted;

#[cfg(feature = "testing")]
pub use scripted::{LinkScript, ScriptedLink};

/// One BeginFrame from a vsync source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkTick {
    /// V(k): the vsync this tick reports. A callback may arrive after it:
    /// the view link's about 0.05 ms after, a CVDisplayLink's 0.50 to 0.74
    /// of a period after ([`TickArrival`]).
    pub timestamp: Instant,
    /// V(k+1): the vsync the next frame should be visible at.
    pub target: Instant,
    /// The source's cadence: the spacing of its ticks, which anchors the
    /// scheduler's slots.
    pub period: Duration,
    /// The display's native period T, its maximum-rate period, when the
    /// tick was taken. It sizes the stage budgets. It equals `period`
    /// unless the OS runs the link below the display's maximum (Low Power
    /// Mode, a thermal or app cap); a source that cannot do that passes its
    /// period twice (S-02).
    pub native_period: Duration,
}

/// Receives ticks and armed deadlines, on the thread that drives the source.
///
/// That is an OS callback thread for a display link, or the process link
/// thread (`link_thread`), which polls grids and fires armed deadlines.
/// Implementations must be cheap, must only record and notify, and must not
/// call back into the source or its driver: `stop` from a tick would
/// deadlock a source that joins its thread, and the link thread calls sinks
/// with its registry locked, so a sink that calls its `LinkHandle` deadlocks
/// (see the `link_thread` module doc).
///
/// A sink must tolerate a tick after its source was stopped, until the
/// source is dropped and, for the view link, until the invalidation that
/// its drop posts has run on its delivery run loop ([`VsyncSource::stop`]
/// says which sources can deliver one). The source keeps the sink alive
/// that long.
pub trait LinkSink: Send + Sync {
    /// A vsync happened.
    fn tick(&self, tick: LinkTick);

    /// A deadline armed through `LinkHandle::arm_deadline` came due. `at` is
    /// exactly the instant passed to `arm_deadline`, not the time it fired:
    /// a host that tracks the deadline it armed clears it only when `at`
    /// equals it (kui's window task does), so a deadline that came due
    /// before a re-arm replaced it leaves the new one armed.
    fn deadline(&self, _at: Instant) {}
}

/// Which kind of source drives a window. Exactly the three V1 sources, as
/// [`select_source`] and [`fallback_after`] match them; a test's
/// `ScriptedLink` reports `DeadlineGrid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VsyncKind {
    /// `NSView.displayLink` (macOS 14+), the primary source.
    ViewDisplayLink,
    /// CVDisplayLink, the fallback before macOS 14 or when the view link fails.
    CvDisplayLink,
    /// A `next += T` deadline grid: hidden windows, tests and other platforms.
    DeadlineGrid,
}

/// When a source's ticks reach the window, measured from the vsync each one
/// reports (V(k)).
///
/// [`VsyncKind::tick_arrival`] gives each kind's, and the host passes it to
/// the window's [`FrameScheduler`](crate::FrameScheduler)
/// (`set_tick_arrival`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TickArrival {
    /// Just after V(k): the view link (p50 0.055 ms after it) and the grid.
    /// A slot whose tick has not come waits a quarter period for it, so a
    /// tick starts its own frame and the timer only backs it up.
    #[default]
    Punctual,
    /// Well after V(k), on every tick: a CVDisplayLink callback runs 0.50 to
    /// 0.74 of a period after the vsync it reports (macOS 27, the 120 Hz
    /// panel). Waiting for it would only start each frame later, so a slot
    /// starts at its extrapolated V(k), and the tick re-anchors the grid and
    /// claims the frame already made.
    Late,
}

impl VsyncKind {
    /// When this kind's ticks arrive. Only CVDisplayLink's are late.
    pub const fn tick_arrival(self) -> TickArrival {
        match self {
            Self::CvDisplayLink => TickArrival::Late,
            Self::ViewDisplayLink | Self::DeadlineGrid => TickArrival::Punctual,
        }
    }
}

/// A BeginFrame source. The FrameScheduler asks for it through
/// `wants_link`; the host starts and stops it.
pub trait VsyncSource: Send {
    /// Start delivering ticks. Idempotent.
    fn start(&mut self);
    /// Stop delivering ticks. Idempotent.
    ///
    /// The grid and the CV link deliver no tick after it returns. A source
    /// that ticks from an OS callback on another thread may only ask that
    /// thread to pause (the view link does): a callback already in flight
    /// or already due there can still tick the sink after `stop` returns,
    /// and none does once the pause applies. Every source keeps its sink
    /// alive until it is dropped, so a late tick always finds its sink.
    fn stop(&mut self);
    /// Whether ticks are being delivered.
    fn is_running(&self) -> bool;
    /// The source's kind, fixed for its lifetime: a retarget or a period
    /// change keeps it. [`LinkThread::register`](crate::link_thread::LinkThread::register)
    /// reads it once, and the window's [`FrameScheduler`](crate::FrameScheduler)
    /// paces its slots by the arrival it implies
    /// ([`VsyncKind::tick_arrival`]), so a source that changed kind would
    /// leave its window pacing for the wrong arrival.
    fn kind(&self) -> VsyncKind;

    /// When the link thread must next call [`Self::poll`], for a source it
    /// drives by deadline (the grid). `None` for a stopped source and for
    /// one that ticks from an OS callback (the display links).
    fn next_deadline(&self) -> Option<Instant> {
        None
    }

    /// Deliver the tick due at `now`, if any.
    ///
    /// A stopped source, or one polled before its deadline, delivers
    /// nothing. Called by the source's driver (the link thread in the app).
    /// The default does nothing: a source that ticks from an OS callback is
    /// never polled.
    ///
    /// After a poll at `now`, [`Self::next_deadline`] must be `None` or later
    /// than `now`: the link thread polls again as soon as it is due, so a
    /// deadline left at or before `now` spins that thread.
    fn poll(&mut self, _now: Instant) {}

    /// The display's refresh period changed.
    ///
    /// Only the grid uses it: it sanitizes the period (see
    /// [`sanitize_period`]), its pending deadline keeps its place, and the
    /// new period applies from the next tick. A display link follows the
    /// display by itself, so the default does nothing.
    fn set_period(&mut self, _period: Duration) {}
}

/// Floor for any refresh period: 2.5 ms, the 400 Hz ceiling
/// ([`rate::MAX_NATIVE_HZ`]).
///
/// ADR-046 decision 31 certifies 60 to 240 Hz; a shorter period is no
/// display KUI supports, so it is taken for a corrupt report. For the
/// default m ([`crate::LATCH_RESERVE`]) it keeps T above m + h + a, so
/// every stage budget is positive ([`crate::StageBudgets::for_period`]); a
/// configured m of 2.2 ms or more leaves every stage budget at zero here.
pub const MIN_PERIOD: Duration = Duration::from_micros(2_500);

/// Period used when a caller supplies one below [`MIN_PERIOD`] (120 Hz).
pub const DEFAULT_PERIOD: Duration = Duration::from_nanos(8_333_333);

/// `period`, or [`DEFAULT_PERIOD`] when it is below [`MIN_PERIOD`].
pub const fn sanitize_period(period: Duration) -> Duration {
    if period.as_nanos() < MIN_PERIOD.as_nanos() {
        DEFAULT_PERIOD
    } else {
        period
    }
}

/// A deadline grid: ticks at `start + n·T`, polled by the link thread.
///
/// It owns no thread and has no phase lock to the display: the process link
/// thread (`link_thread::LinkThread`) polls it at
/// [`VsyncSource::next_deadline`]. A late poll delivers one tick, for the
/// latest grid point at or before `now`; the points it missed are skipped,
/// never queued. `start` anchors the grid on `Instant::now()`; the crate doc
/// lists every clock read in this crate.
pub struct DeadlineGrid {
    period: Duration,
    sink: Arc<dyn LinkSink>,
    next: Option<Instant>,
}

impl DeadlineGrid {
    /// A stopped grid with period `period` (sanitized) that ticks into
    /// `sink`.
    pub fn new(period: Duration, sink: Arc<dyn LinkSink>) -> Self {
        Self {
            period: sanitize_period(period),
            sink,
            next: None,
        }
    }

    /// Change the period (sanitized). The pending deadline keeps its place;
    /// the new period applies from the next tick.
    pub fn set_period(&mut self, period: Duration) {
        self.period = sanitize_period(period);
    }

    /// The current period.
    pub const fn period(&self) -> Duration {
        self.period
    }
}

impl VsyncSource for DeadlineGrid {
    fn start(&mut self) {
        if self.next.is_none() {
            self.next = Some(Instant::now() + self.period);
        }
    }

    fn stop(&mut self) {
        self.next = None;
    }

    fn is_running(&self) -> bool {
        self.next.is_some()
    }

    fn kind(&self) -> VsyncKind {
        VsyncKind::DeadlineGrid
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.next
    }

    fn poll(&mut self, now: Instant) {
        let Some(due) = self.next else {
            return;
        };
        if due > now {
            return;
        }
        let behind = now.duration_since(due).as_nanos() / self.period.as_nanos();
        let skipped = u32::try_from(behind).unwrap_or(u32::MAX);
        let timestamp = self
            .period
            .checked_mul(skipped)
            .map_or(now, |skip| due + skip);
        let target = timestamp + self.period;
        self.next = Some(target);
        self.sink.tick(LinkTick {
            timestamp,
            target,
            period: self.period,
            native_period: self.period,
        });
    }

    /// Same as the inherent [`DeadlineGrid::set_period`]. The link thread
    /// only reaches a grid through this override.
    fn set_period(&mut self, period: Duration) {
        // Inherent methods win path resolution, so this is not recursion.
        Self::set_period(self, period);
    }
}

pub mod rate;

#[cfg(target_os = "macos")]
pub mod macos;

/// Why a platform vsync source could not be created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// This platform or OS version has no such source.
    Unsupported,
    /// The source must be created on the main thread.
    NotMainThread,
    /// The OS refused to create or configure the source (its status code).
    CreateFailed(i32),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("vsync source unsupported on this platform or OS"),
            Self::NotMainThread => f.write_str("vsync source must be created on the main thread"),
            Self::CreateFailed(status) => write!(f, "vsync source creation failed ({status})"),
        }
    }
}

impl std::error::Error for LinkError {}

/// What the host knows when it picks a window's vsync source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VsyncCaps {
    /// `NSView.displayLink` exists (macOS 14 or later).
    pub view_link: bool,
    /// CVDisplayLink exists (macOS).
    pub cv_link: bool,
    /// The window is on screen; hidden windows use the deadline grid.
    pub visible: bool,
    /// A devtools override (`KUI_FORCE_VSYNC`), tried first.
    pub forced: Option<VsyncKind>,
}

impl VsyncCaps {
    /// The running process's capabilities for a window that is `visible`.
    pub fn detect(visible: bool) -> Self {
        Self {
            view_link: view_link_available(),
            cv_link: cfg!(target_os = "macos"),
            visible,
            forced: None,
        }
    }
}

#[cfg(target_os = "macos")]
fn view_link_available() -> bool {
    objc2_06::available!(macos = 14.0)
}

#[cfg(not(target_os = "macos"))]
const fn view_link_available() -> bool {
    false
}

/// The preferred source for a window.
///
/// The NSView link on macOS 14+, then CVDisplayLink, then the deadline
/// grid. A hidden window always gets the grid; a forced kind wins.
pub fn select_source(caps: VsyncCaps) -> VsyncKind {
    if let Some(kind) = caps.forced {
        return kind;
    }
    if !caps.visible {
        return VsyncKind::DeadlineGrid;
    }
    if caps.view_link {
        VsyncKind::ViewDisplayLink
    } else if caps.cv_link {
        VsyncKind::CvDisplayLink
    } else {
        VsyncKind::DeadlineGrid
    }
}

/// The source to try after `kind` fails to create.
///
/// `None` after the grid, which cannot fail.
pub const fn fallback_after(kind: VsyncKind) -> Option<VsyncKind> {
    match kind {
        VsyncKind::ViewDisplayLink => Some(VsyncKind::CvDisplayLink),
        VsyncKind::CvDisplayLink => Some(VsyncKind::DeadlineGrid),
        VsyncKind::DeadlineGrid => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{
        DEFAULT_PERIOD, DeadlineGrid, LinkSink, LinkTick, MIN_PERIOD, VsyncKind, VsyncSource,
        sanitize_period,
    };

    #[derive(Default)]
    struct Recorder(Mutex<Vec<LinkTick>>);

    impl LinkSink for Recorder {
        fn tick(&self, tick: LinkTick) {
            self.0.lock().unwrap().push(tick);
        }
    }

    impl Recorder {
        fn ticks(&self) -> Vec<LinkTick> {
            self.0.lock().unwrap().clone()
        }
    }

    #[test]
    fn periods_below_the_400_hz_ceiling_fall_back_to_120_hz() {
        assert_eq!(MIN_PERIOD, Duration::from_micros(2_500));
        assert_eq!(sanitize_period(Duration::ZERO), DEFAULT_PERIOD);
        assert_eq!(sanitize_period(Duration::from_micros(999)), DEFAULT_PERIOD);
        assert_eq!(
            sanitize_period(Duration::from_nanos(2_499_999)),
            DEFAULT_PERIOD
        );
        assert_eq!(sanitize_period(MIN_PERIOD), MIN_PERIOD);
        let sixty = Duration::from_nanos(16_666_667);
        assert_eq!(sanitize_period(sixty), sixty);
    }

    #[test]
    fn the_grid_ticks_at_its_deadlines_skips_missed_points_and_stops() {
        let recorder = Arc::new(Recorder::default());
        let period = Duration::from_millis(4);
        let mut grid = DeadlineGrid::new(period, recorder.clone());
        assert_eq!(grid.kind(), VsyncKind::DeadlineGrid);
        assert!(!grid.is_running());
        assert_eq!(grid.next_deadline(), None, "a stopped grid is never due");
        let before = Instant::now();
        grid.start();
        let first = grid.next_deadline().expect("a running grid has a deadline");
        assert!(first >= before + period);
        grid.start();
        assert_eq!(grid.next_deadline(), Some(first), "start is idempotent");
        assert!(grid.is_running());
        grid.poll(first - Duration::from_micros(1));
        assert!(recorder.ticks().is_empty(), "no tick before its deadline");
        grid.poll(first);
        // 12.5 ms late: the points at +4 and +8 ms are skipped, +12 ms ticks.
        grid.poll(first + Duration::from_micros(12_500));
        let ticks = recorder.ticks();
        assert_eq!(ticks.len(), 2, "missed points are skipped, never queued");
        assert_eq!(
            ticks[0],
            LinkTick {
                timestamp: first,
                target: first + period,
                period,
                native_period: period,
            }
        );
        assert_eq!(ticks[1].timestamp, first + period * 3);
        assert_eq!(ticks[1].target, first + period * 4);
        assert_eq!(grid.next_deadline(), Some(first + period * 4));
        grid.stop();
        assert!(!grid.is_running());
        assert_eq!(grid.next_deadline(), None);
        grid.poll(first + period * 10);
        assert_eq!(recorder.ticks().len(), 2, "ticked after stop");
    }

    #[test]
    fn set_period_applies_from_the_next_tick() {
        let recorder = Arc::new(Recorder::default());
        let mut grid = DeadlineGrid::new(Duration::from_millis(4), recorder.clone());
        grid.start();
        let first = grid.next_deadline().expect("a running grid has a deadline");
        grid.set_period(Duration::from_millis(5));
        grid.poll(first);
        let tick = recorder.ticks()[0];
        assert_eq!(
            tick.timestamp, first,
            "the pending deadline keeps its place"
        );
        assert_eq!(tick.period, Duration::from_millis(5));
        assert_eq!(tick.target, first + Duration::from_millis(5));
        assert_eq!(grid.next_deadline(), Some(first + Duration::from_millis(5)));
    }
}

#[cfg(test)]
mod polled_grid_tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;

    #[derive(Default)]
    struct TickLog(Mutex<Vec<LinkTick>>);

    impl LinkSink for TickLog {
        fn tick(&self, tick: LinkTick) {
            self.0.lock().expect("tick log").push(tick);
        }
    }

    #[test]
    fn a_polled_grid_ticks_one_period_apart_and_skips_missed_ticks() {
        let period = Duration::from_millis(4);
        let log = Arc::new(TickLog::default());
        let mut grid = DeadlineGrid::new(period, log.clone());
        assert_eq!(grid.next_deadline(), None, "a stopped grid is never due");
        grid.start();
        let first = grid.next_deadline().expect("a running grid has a deadline");
        grid.poll(first - Duration::from_micros(1));
        assert!(
            log.0.lock().expect("log").is_empty(),
            "no tick before its deadline"
        );
        grid.poll(first);
        grid.poll(first + Duration::from_micros(12_500));
        let ticks = log.0.lock().expect("log").clone();
        assert_eq!(ticks.len(), 2, "missed ticks are skipped, never queued");
        assert_eq!(ticks[0].timestamp, first);
        assert_eq!(ticks[0].target, first + period);
        assert_eq!(
            ticks[1].timestamp,
            first + Duration::from_millis(12),
            "the latest grid instant at or before now"
        );
        assert_eq!(ticks[1].period, period);
        assert_eq!(
            grid.next_deadline(),
            Some(first + Duration::from_millis(16))
        );
        // Through the trait, as the link thread reaches the grid. The
        // inherent `set_period` is covered by `vsync::tests`.
        let source: &mut dyn VsyncSource = &mut grid;
        source.set_period(Duration::from_millis(5));
        grid.poll(first + Duration::from_millis(16));
        let last = *log.0.lock().expect("log").last().expect("tick");
        assert_eq!(
            last.target,
            first + Duration::from_millis(21),
            "a new period applies from the next tick"
        );
        grid.stop();
        assert_eq!(grid.next_deadline(), None);
    }

    #[test]
    fn the_default_link_sink_ignores_deadlines() {
        TickLog::default().deadline(Instant::now());
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    const ALL: VsyncCaps = VsyncCaps {
        view_link: true,
        cv_link: true,
        visible: true,
        forced: None,
    };

    #[test]
    fn a_visible_window_on_macos_14_gets_the_view_link() {
        assert_eq!(select_source(ALL), VsyncKind::ViewDisplayLink);
    }

    #[test]
    fn before_macos_14_the_cv_link_is_chosen() {
        let caps = VsyncCaps {
            view_link: false,
            ..ALL
        };
        assert_eq!(select_source(caps), VsyncKind::CvDisplayLink);
    }

    #[test]
    fn other_platforms_use_the_deadline_grid() {
        let caps = VsyncCaps {
            view_link: false,
            cv_link: false,
            ..ALL
        };
        assert_eq!(select_source(caps), VsyncKind::DeadlineGrid);
    }

    #[test]
    fn a_hidden_window_uses_the_deadline_grid() {
        let caps = VsyncCaps {
            visible: false,
            ..ALL
        };
        assert_eq!(select_source(caps), VsyncKind::DeadlineGrid);
    }

    #[test]
    fn a_forced_kind_wins() {
        let cv = VsyncCaps {
            forced: Some(VsyncKind::CvDisplayLink),
            ..ALL
        };
        assert_eq!(select_source(cv), VsyncKind::CvDisplayLink);
        let grid = VsyncCaps {
            forced: Some(VsyncKind::DeadlineGrid),
            ..ALL
        };
        assert_eq!(select_source(grid), VsyncKind::DeadlineGrid);
    }

    /// The override is read before the window's visibility.
    #[test]
    fn a_forced_kind_wins_on_a_hidden_window() {
        let caps = VsyncCaps {
            visible: false,
            forced: Some(VsyncKind::ViewDisplayLink),
            ..ALL
        };
        assert_eq!(select_source(caps), VsyncKind::ViewDisplayLink);
    }

    #[test]
    fn failures_fall_back_view_then_cv_then_grid() {
        assert_eq!(
            fallback_after(VsyncKind::ViewDisplayLink),
            Some(VsyncKind::CvDisplayLink)
        );
        assert_eq!(
            fallback_after(VsyncKind::CvDisplayLink),
            Some(VsyncKind::DeadlineGrid)
        );
        assert_eq!(
            fallback_after(VsyncKind::DeadlineGrid),
            None,
            "the grid cannot fail"
        );
    }

    #[test]
    fn detection_matches_the_platform() {
        let caps = VsyncCaps::detect(true);
        assert_eq!(caps.cv_link, cfg!(target_os = "macos"));
        assert!(caps.visible);
        assert_eq!(caps.forced, None);
        assert!(
            !VsyncCaps::detect(false).visible,
            "a hidden window stays hidden"
        );
        // An independent reading of the OS version: `detect` asks objc2's
        // `available!` (a sysctl), this asks Foundation.
        #[cfg(target_os = "macos")]
        {
            let major = objc2_foundation_03::NSProcessInfo::processInfo()
                .operatingSystemVersion()
                .majorVersion;
            assert_eq!(
                caps.view_link,
                major >= 14,
                "NSView.displayLink needs macOS 14; this is {major}"
            );
        }
        #[cfg(not(target_os = "macos"))]
        assert!(!caps.view_link);
    }
}
