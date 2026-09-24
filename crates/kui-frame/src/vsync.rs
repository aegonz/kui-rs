//! Vsync sources: the BeginFrame trait and the deadline-grid fallback.
//!
//! The grid (`next += T`) serves hidden windows, tests and platforms without
//! a display link. It is passive: whoever drives it (loop-input's link
//! thread) calls `poll` at its `next_deadline`. The macOS display links
//! arrive in the display-link-host plan as `vsync::macos`.

use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "testing")]
mod scripted;

#[cfg(feature = "testing")]
pub use scripted::{LinkScript, ScriptedLink};

/// One BeginFrame from a vsync source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkTick {
    /// V(k): the vsync this tick reports. A callback may arrive after it.
    pub timestamp: Instant,
    /// V(k+1): the vsync the next frame should be visible at.
    pub target: Instant,
    /// The source's current refresh period.
    pub period: Duration,
}

/// Receives ticks, on the thread that runs the source.
///
/// That is an OS callback thread, or the driver that polls a grid.
/// Implementations must be cheap and must not call back into the source
/// (`stop` from a tick would deadlock a source that joins its thread).
pub trait LinkSink: Send + Sync {
    /// A vsync happened.
    fn tick(&self, tick: LinkTick);
}

/// Which kind of source drives a window. Exactly the three V1 sources, as
/// display-link-host's `select_source` and `fallback_after` match them; a
/// test's `ScriptedLink` reports `DeadlineGrid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VsyncKind {
    /// `NSView.displayLink` (macOS 14+), the primary source.
    ViewDisplayLink,
    /// CVDisplayLink, the fallback before macOS 14 or when the view link fails.
    CvDisplayLink,
    /// A `next += T` deadline grid: hidden windows, tests and other platforms.
    DeadlineGrid,
}

/// A BeginFrame source. The FrameScheduler asks for it through
/// `wants_link`; the host starts and stops it.
pub trait VsyncSource: Send {
    /// Start delivering ticks. Idempotent.
    fn start(&mut self);
    /// Stop delivering ticks. Idempotent; no tick is delivered after it
    /// returns.
    fn stop(&mut self);
    /// Whether ticks are being delivered.
    fn is_running(&self) -> bool;
    /// The source's kind.
    fn kind(&self) -> VsyncKind;
}

/// Floor for any refresh period: a shorter one is a corrupt monitor report.
pub const MIN_PERIOD: Duration = Duration::from_millis(1);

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

/// A deadline grid: ticks at `start + n·T`, polled by its driver.
///
/// It is passive and owns no thread: its driver calls [`poll`](Self::poll)
/// at [`next_deadline`](Self::next_deadline) (loop-input's process link
/// thread in the app, a test directly). A late poll delivers one tick, for
/// the latest grid point at or before `now`; the points it missed are
/// skipped, never queued. `start` anchors the grid on `Instant::now()`, the
/// one clock read in this crate outside [`SystemClock`](crate::SystemClock).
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

    /// The grid point the driver must next poll at; `None` while stopped.
    pub const fn next_deadline(&self) -> Option<Instant> {
        self.next
    }

    /// Deliver the tick due at `now`, if any: the latest grid point at or
    /// before `now`. A stopped grid, or one polled early, delivers nothing.
    pub fn poll(&mut self, now: Instant) {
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
        });
    }

    /// Change the period (sanitized). The pending deadline keeps its place;
    /// the new period applies from the next tick.
    pub fn set_period(&mut self, period: Duration) {
        self.period = sanitize_period(period);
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
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{
        DEFAULT_PERIOD, DeadlineGrid, LinkSink, LinkTick, VsyncKind, VsyncSource, sanitize_period,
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
    fn periods_below_a_millisecond_fall_back_to_120_hz() {
        assert_eq!(sanitize_period(Duration::ZERO), DEFAULT_PERIOD);
        assert_eq!(sanitize_period(Duration::from_micros(999)), DEFAULT_PERIOD);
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
