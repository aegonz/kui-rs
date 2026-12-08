//! Vsync sources: the BeginFrame trait, source selection ([`select_source`],
//! [`fallback_after`]), the deadline-grid fallback, the native-rate follower
//! ([`rate`]) and the macOS display link (`macos`).
//!
//! The grid (`next += T`) serves hidden windows, tests and platforms without
//! a display link. It is passive: whoever drives it (the process link
//! thread, `link_thread`) calls `poll` at its `next_deadline`. The macOS
//! display link is in `vsync::macos` (`ViewDisplayLink`); [`select_source`]
//! picks a window's source.

use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "testing")]
mod scripted;

#[cfg(feature = "testing")]
pub use scripted::{LinkScript, ScriptedLink};

/// One BeginFrame from a vsync source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkTick {
    /// V(k): the vsync this tick reports. A callback arrives just after it:
    /// the view link's about 0.05 ms after (p50).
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

/// Which kind of source drives a window.
///
/// Exactly the two sources, as [`select_source`] and [`fallback_after`]
/// match them; a test's `ScriptedLink` reports `DeadlineGrid`. Both tick
/// just after the vsync they report, so a slot whose tick has not come
/// waits a quarter period for it (the FrameScheduler's tick grace).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VsyncKind {
    /// `NSView.displayLink` (macOS 14+): every visible window's on macOS.
    ViewDisplayLink,
    /// A `next += T` deadline grid: hidden windows, tests, other platforms,
    /// and a window whose view link cannot be made.
    DeadlineGrid,
}

/// A BeginFrame source. The FrameScheduler asks for it through
/// `wants_link`; the host starts and stops it.
pub trait VsyncSource: Send {
    /// Start delivering ticks. Idempotent.
    fn start(&mut self);
    /// Stop delivering ticks. Idempotent.
    ///
    /// The grid delivers no tick after it returns. A source that ticks from
    /// an OS callback on another thread may only ask that thread to pause
    /// (the view link does): a callback already in flight or already due
    /// there can still tick the sink after `stop` returns, and none does
    /// once the pause applies. Every source keeps its sink
    /// alive until it is dropped, so a late tick always finds its sink.
    fn stop(&mut self);
    /// Whether ticks are being delivered.
    fn is_running(&self) -> bool;
    /// The source's kind, fixed for its lifetime: a period change keeps it.
    fn kind(&self) -> VsyncKind;

    /// When the link thread must next call [`Self::poll`], for a source it
    /// drives by deadline (the grid). `None` for a stopped source and for
    /// one that ticks from an OS callback (the view link).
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
/// never queued. The first `start` anchors the grid on `Instant::now()`; a
/// restart resumes the same lattice, at its first point after the clock
/// (F-659), so a stopped and restarted grid ticks on the grid it ticked on
/// before. The crate doc lists every clock read in this crate.
pub struct DeadlineGrid {
    period: Duration,
    sink: Arc<dyn LinkSink>,
    next: Option<Instant>,
    /// A point of the lattice the grid ticked on, kept across a stop.
    lattice: Option<Instant>,
}

impl DeadlineGrid {
    /// A stopped grid with period `period` (sanitized) that ticks into
    /// `sink`.
    pub fn new(period: Duration, sink: Arc<dyn LinkSink>) -> Self {
        Self {
            period: sanitize_period(period),
            sink,
            next: None,
            lattice: None,
        }
    }

    /// The deadline a start at `now` arms: the first point of the kept
    /// lattice after `now` (one remainder), or a period after `now` on a
    /// grid that never ran. The kept point can lie ahead of `now` (a stop
    /// and start inside one period, or a shorter period set since): the
    /// lattice then steps back from it, so the deadline is never more than
    /// a period away.
    fn first_after(&self, now: Instant) -> Instant {
        let Some(point) = self.lattice else {
            return now + self.period;
        };
        let period = self.period.as_nanos();
        let ahead = match now.checked_duration_since(point) {
            Some(behind) => period - behind.as_nanos() % period,
            None => match (point - now).as_nanos() % period {
                0 => period,
                ahead => ahead,
            },
        };
        now + Duration::from_nanos(u64::try_from(ahead).unwrap_or(u64::MAX))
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
            self.next = Some(self.first_after(Instant::now()));
        }
    }

    fn stop(&mut self) {
        if let Some(next) = self.next.take() {
            self.lattice = Some(next);
        }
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
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("vsync source unsupported on this platform or OS"),
            Self::NotMainThread => f.write_str("vsync source must be created on the main thread"),
        }
    }
}

impl std::error::Error for LinkError {}

/// What the host knows when it picks a window's vsync source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VsyncCaps {
    /// `NSView.displayLink` exists (macOS 14 or later).
    pub view_link: bool,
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
            visible,
            forced: None,
        }
    }
}

/// kui builds for macOS 14 or later (the workspace's
/// `MACOSX_DEPLOYMENT_TARGET`, `.cargo/config.toml`), so in its own builds
/// `available!` folds to `true` at compile time. An app that builds
/// kui-frame for an older target gets a run-time check at window creation
/// instead: below macOS 14 kui-frame gives its windows the deadline grid,
/// not an unrecognized-selector exception. kui-host's display reads need
/// macOS 12, so a kui-app app gets that grid on macOS 12 and 13 only.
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
/// The NSView link on macOS 14+, else the deadline grid. A hidden window
/// always gets the grid; a forced kind wins.
pub fn select_source(caps: VsyncCaps) -> VsyncKind {
    if let Some(kind) = caps.forced {
        return kind;
    }
    if caps.visible && caps.view_link {
        VsyncKind::ViewDisplayLink
    } else {
        VsyncKind::DeadlineGrid
    }
}

/// The source to try after `kind` fails to create.
///
/// `None` after the grid, which cannot fail.
pub const fn fallback_after(kind: VsyncKind) -> Option<VsyncKind> {
    match kind {
        VsyncKind::ViewDisplayLink => Some(VsyncKind::DeadlineGrid),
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

    /// F-659: a restarted grid resumes its lattice at the first point after
    /// the clock, never re-phased by the restart: at once (its next point
    /// still ahead), and after a long park (the point a remainder past the
    /// clock, `first_after`), at the period in force, a shorter one with the
    /// kept point still ahead too. A grid that never ran starts a period
    /// after the clock.
    #[test]
    fn a_restarted_grid_resumes_its_lattice() {
        let recorder = Arc::new(Recorder::default());
        let period = Duration::from_millis(4);
        let mut grid = DeadlineGrid::new(period, recorder.clone());
        let now = Instant::now();
        assert_eq!(grid.first_after(now), now + period, "never ran");
        grid.start();
        let first = grid.next_deadline().expect("running");
        grid.poll(first);
        grid.stop();
        // At once, on a made-up clock half a period before the kept point
        // (`first + period`): a start resumes on that point. The real start
        // lands on the lattice whatever the real clock read (polled ahead of
        // it here), and the point it armed is the one a stop keeps.
        assert_eq!(
            grid.first_after(first + period / 2),
            first + period,
            "at once"
        );
        assert_eq!(
            grid.first_after(first + period),
            first + period * 2,
            "on the kept point: the next one"
        );
        grid.start();
        let kept = grid.next_deadline().expect("running");
        assert_eq!(
            (kept - first).as_nanos() % period.as_nanos(),
            0,
            "started on the lattice"
        );
        grid.stop();
        let lattice = |at: Instant| (at - first).as_nanos() % period.as_nanos();
        for park in [
            Duration::from_secs(3),
            Duration::from_secs(3) + Duration::from_micros(1_700),
            Duration::from_mins(10) + Duration::from_nanos(1),
        ] {
            let now = first + park;
            let next = grid.first_after(now);
            assert!(
                next > now && next - now <= period,
                "{park:?}: within a period"
            );
            assert_eq!(lattice(next), 0, "{park:?}: on the lattice");
        }
        let on = first + period * 750;
        assert_eq!(
            grid.first_after(on),
            on + period,
            "on a point: the next one"
        );
        // The kept point ahead of the clock under a shorter period: the
        // first point a whole number of new periods before it, after the
        // clock; on one, the next.
        let ms = Duration::from_millis;
        grid.set_period(ms(3));
        assert_eq!(
            grid.first_after(kept - Duration::from_micros(7_500)),
            kept - ms(6),
            "a shorter period"
        );
        assert_eq!(
            grid.first_after(kept - ms(6)),
            kept - ms(3),
            "a shorter period, on a point"
        );
        grid.set_period(Duration::from_millis(5));
        let next = grid.first_after(first + Duration::from_secs(1));
        assert_eq!(
            (next - kept).as_nanos() % 5_000_000,
            0,
            "the new period from the kept point"
        );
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
        visible: true,
        forced: None,
    };

    #[test]
    fn a_visible_window_on_macos_14_gets_the_view_link() {
        assert_eq!(select_source(ALL), VsyncKind::ViewDisplayLink);
    }

    /// Other platforms, and an app built for a macOS below 14 running there.
    #[test]
    fn without_the_view_link_a_window_gets_the_deadline_grid() {
        let caps = VsyncCaps {
            view_link: false,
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
    fn a_failed_view_link_falls_back_to_the_grid() {
        assert_eq!(
            fallback_after(VsyncKind::ViewDisplayLink),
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
        assert!(caps.visible);
        assert_eq!(caps.forced, None);
        assert!(
            !VsyncCaps::detect(false).visible,
            "a hidden window stays hidden"
        );
        // An independent reading of the OS version: `detect` asks objc2's
        // `available!` (settled at compile time in this workspace's macOS 14
        // builds, a run-time check below that target), this asks Foundation.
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

    /// kui builds for macOS 14 or later, so the loader refuses its binaries
    /// on an older macOS, which has no `NSView.displayLink`. This test
    /// binary's `LC_BUILD_VERSION` load command carries the floor that the
    /// workspace's `MACOSX_DEPLOYMENT_TARGET` (`.cargo/config.toml`) set.
    #[cfg(target_os = "macos")]
    #[test]
    fn kui_builds_for_macos_14_or_later() {
        use std::io::Read;

        const LC_BUILD_VERSION: u32 = 0x32;
        const PLATFORM_MACOS: u32 = 1;
        let word = |bytes: &[u8], at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let size = |word: u32| usize::try_from(word).expect("a size");
        let exe = std::env::current_exe().expect("the test binary");
        let mut file = std::fs::File::open(exe).expect("open it");
        let mut header = [0; 32];
        file.read_exact(&mut header).expect("its header");
        assert_eq!(word(&header, 0), 0xfeed_facf, "a 64-bit Mach-O");
        let mut commands = vec![0; size(word(&header, 20))];
        file.read_exact(&mut commands).expect("its load commands");
        let mut at = 0;
        let mut minos = None;
        for _ in 0..word(&header, 16) {
            let command = word(&commands, at);
            if command == LC_BUILD_VERSION && word(&commands, at + 8) == PLATFORM_MACOS {
                minos = Some(word(&commands, at + 12));
            }
            at += size(word(&commands, at + 4));
        }
        let minos = minos.expect("a macOS LC_BUILD_VERSION");
        assert!(
            minos >> 16 >= 14,
            "built for macOS {}.{}",
            minos >> 16,
            (minos >> 8) & 0xff
        );
    }
}
