//! `NSView.displayLink(target:selector:)`, the primary vsync source.
//!
//! macOS 14+ (V1-D05). The link is created on the main thread from a
//! borrowed AppKit `WindowHandle`, starts paused, and is added to the run
//! loop that [`DELIVERY`] names. Each tick converts `timestamp` and
//! `targetTimestamp` (host seconds) to `Instant` through a resampled
//! [`HostClock`] and hands a [`LinkTick`] to the window's sink.
//!
//! The native rate (ADR-047 O6, native-rate amendment of 2026-09-25):
//! `start` requests the fixed range (F, F, F), where F is the maximum
//! refresh rate of the view's display. F is seeded from the window's
//! `NSScreen` on the main thread, then re-derived from `duration` on every
//! tick. When it changes (the window moved to another display), the tick
//! re-requests the range, which takes effect on the next callback, and
//! reports the new display's frame time as its period. F is whole Hz, but
//! the native period T is exact: the screen's `minimumRefreshInterval`
//! until the first callback, then the link's `duration`, so a 59.94 Hz mode
//! keeps 16.683 ms. The first `duration` always replaces the screen's
//! value. After it T is held within T/1024 from one `duration` to the next,
//! so it changes only with the display or its mode.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use objc2_06::rc::Retained;
use objc2_06::runtime::{NSObject, NSObjectProtocol};
use objc2_06::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send, sel};
use objc2_app_kit_03::NSView;
use objc2_foundation_03::{NSRunLoop, NSRunLoopCommonModes};
use objc2_quartz_core_03::{CADisplayLink, CAFrameRateRange};
use raw_window_handle::{RawWindowHandle, WindowHandle};

use super::RunState;
use super::host_time::{HostClock, secs_to_host_ns};
use crate::link_thread::LinkRunLoop;
use crate::vsync::rate::{RateFollower, RateRequest, ScreenRates, period_from_secs};
use crate::vsync::{DEFAULT_PERIOD, LinkError};
use crate::{LinkSink, LinkTick, VsyncKind, VsyncSource};

/// Where display-link ticks are delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The process-wide `kui-link-rl` run loop.
    LinkThread,
    /// The main run loop; ticks are forwarded to the sink from there.
    MainRunLoop,
}

/// The delivery the owner-run spike selected.
///
/// See docs/perf/v2-v1-display-link-spike.md.
pub const DELIVERY: Delivery = Delivery::LinkThread;

impl Delivery {
    fn run_loop(self) -> &'static LinkRunLoop {
        match self {
            Self::LinkThread => LinkRunLoop::global(),
            Self::MainRunLoop => LinkRunLoop::main(),
        }
    }
}

struct TargetIvars {
    sink: Arc<dyn LinkSink>,
    clock: Cell<HostClock>,
    rate: Arc<RateFollower>,
}

const _: () = assert!(
    align_of::<TargetIvars>() <= 8,
    "objc2 0.6 registers no ivars aligned past 8 bytes"
);

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and LinkTarget does
    // not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = TargetIvars]
    struct LinkTarget;

    impl LinkTarget {
        #[unsafe(method(tick:))]
        fn tick(&self, link: &CADisplayLink) {
            let ivars = self.ivars();
            let timestamp = link.timestamp();
            // The tick's own host time says whether the clock pair is a
            // second old, so a tick that keeps it reads no clock.
            let mut clock = ivars.clock.get();
            if clock.is_stale_at_host_ns(secs_to_host_ns(timestamp)) {
                clock = HostClock::sample();
                ivars.clock.set(clock);
            }
            let (tick, request) = on_callback(
                &ivars.rate,
                &clock,
                timestamp,
                link.targetTimestamp(),
                link.duration(),
            );
            if let Some(request) = request {
                apply_range(link, request);
            }
            ivars.sink.tick(tick);
        }
    }

    unsafe impl NSObjectProtocol for LinkTarget {}
);

impl LinkTarget {
    fn new(sink: Arc<dyn LinkSink>, rate: Arc<RateFollower>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(TargetIvars {
            sink,
            clock: Cell::new(HostClock::sample()),
            rate,
        });
        // SAFETY: NSObject's designated initializer on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }
}

/// One callback's tick, and the range to request when the display's
/// maximum changed (`tick:` applies it).
///
/// A new maximum means that the window moved to another display. The range
/// requested for it takes effect on the next callback, so this tick reports
/// the new display's frame time, not the gap the old request left it
/// ([`tick_from_link_times`]).
pub(crate) fn on_callback(
    rate: &RateFollower,
    clock: &HostClock,
    timestamp_s: f64,
    target_s: f64,
    duration_s: f64,
) -> (LinkTick, Option<RateRequest>) {
    let request = rate.observe_duration(duration_s);
    let tick = tick_from_link_times(
        clock,
        timestamp_s,
        target_s,
        duration_s,
        request.is_some(),
        || rate.native_period().unwrap_or(DEFAULT_PERIOD),
    );
    // S-02: the display's native period rides every tick. The follower
    // holds it within T/1024 from one `duration` to the next, so the
    // scheduler sees a change only with the display or its mode, and a
    // link the OS runs below the display's maximum still reports it.
    let native_period = rate.native_period().unwrap_or(tick.period);
    (
        LinkTick {
            native_period,
            ..tick
        },
        request,
    )
}

/// The tick for one callback: `timestamp` is V(k), `targetTimestamp` V(k+1).
///
/// The period is the link's cadence, `targetTimestamp − timestamp`, which
/// anchors the scheduler's slots. A gap that no display could have (not
/// finite, or outside 2.5 ms to 1 s, the range `vsync::rate` allows a
/// display's period) falls back to the link's `duration` (the frame time at
/// the display's maximum), and a `duration` that is none to
/// `native_fallback`, the display's native period, which is read only then.
/// No link time panics: `tick:` runs inside a run-loop callout, where a
/// panic aborts the process.
///
/// `rate_changed` marks the callback that saw another display maximum and
/// re-requested the range. Its gap is still the cadence of the old request
/// on the new display, while the new range applies from the next callback,
/// one frame time later (measured on the 120 Hz panel: a request of 75
/// left from a 75 Hz display ticks at 60 Hz, a gap of 16.67 ms;
/// docs/perf/v2-v1-display-link-spike.md, "Rate requests below the
/// display's maximum"). The gap would give the FrameScheduler a period
/// twice the spacing of the two callbacks: the second would round to the
/// first one's slot and be dropped, and one refresh would get no slot. So
/// that tick reports `duration`, the new display's frame time.
///
/// The tick's `native_period` is its `period`; [`on_callback`] replaces it
/// with the display's.
pub(crate) fn tick_from_link_times(
    clock: &HostClock,
    timestamp_s: f64,
    target_s: f64,
    duration_s: f64,
    rate_changed: bool,
    native_fallback: impl FnOnce() -> Duration,
) -> LinkTick {
    let timestamp = clock.to_instant(secs_to_host_ns(timestamp_s));
    let cadence = if rate_changed {
        None
    } else {
        period_from_secs(target_s - timestamp_s)
    };
    let period = cadence
        .or_else(|| period_from_secs(duration_s))
        .unwrap_or_else(native_fallback);
    LinkTick {
        timestamp,
        target: timestamp.checked_add(period).unwrap_or(timestamp),
        period,
        native_period: period,
    }
}

/// Request `request` from `link`, on the link's delivery run loop.
///
/// An invalid range throws `NSInvalidArgumentException` inside Core
/// Animation (measured on macOS 27), so the range is validated first.
/// `RateRequest::native` never builds an invalid one (tested), so this is a
/// guard only.
fn apply_range(link: &CADisplayLink, request: RateRequest) {
    if request.is_valid() {
        link.setPreferredFrameRateRange(CAFrameRateRange {
            minimum: request.minimum,
            maximum: request.maximum,
            preferred: request.preferred,
        });
    }
}

/// `CADisplayLink` is neither `Send` nor `Sync`; this wrapper is.
struct SendLink(Retained<CADisplayLink>);

// SAFETY: once `ViewDisplayLink::new` returns, the link is messaged only by
// jobs on its delivery run loop, one at a time, and by its own callback on
// that run loop. Retain and release are thread-safe.
#[allow(clippy::non_send_fields_in_send_ty)]
unsafe impl Send for SendLink {}
// SAFETY: as above; shared references never message the link off its run
// loop.
unsafe impl Sync for SendLink {}

/// A per-window `NSView.displayLink`, paused until [`VsyncSource::start`].
///
/// Dropping it invalidates the link on its delivery run loop, and returns
/// before that has run: until then the link can still tick its sink (a
/// running link at every vsync, a stopped one as [`VsyncSource::stop`]
/// describes). The sink is released by the invalidation and by nothing
/// earlier, so every such tick finds it.
pub struct ViewDisplayLink {
    /// `Some` until `Drop`, which hands the reference to the invalidation
    /// job so that the link is released on its delivery run loop.
    link: Option<Arc<SendLink>>,
    rate: Arc<RateFollower>,
    delivery: Delivery,
    control: RunState,
}

impl std::fmt::Debug for ViewDisplayLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewDisplayLink")
            .field("native_hz", &self.rate.native_hz())
            .field("delivery", &self.delivery)
            .field("control", &self.control)
            .finish_non_exhaustive()
    }
}

impl ViewDisplayLink {
    /// Create the link for a borrowed AppKit window handle.
    ///
    /// Must be called on the main thread. Fails with `NotMainThread` off it,
    /// and with `Unsupported` before macOS 14 or for a handle that is not
    /// AppKit's. It reads the maximum refresh rate of the window's screen,
    /// which [`VsyncSource::start`] then requests, and its exact period.
    pub fn new(window: WindowHandle<'_>, sink: Arc<dyn LinkSink>) -> Result<Self, LinkError> {
        if MainThreadMarker::new().is_none() {
            return Err(LinkError::NotMainThread);
        }
        if !objc2_06::available!(macos = 14.0) {
            return Err(LinkError::Unsupported);
        }
        let RawWindowHandle::AppKit(appkit) = window.as_raw() else {
            return Err(LinkError::Unsupported);
        };
        // SAFETY: `WindowHandle` guarantees that its pointers are valid and
        // not dangling for the handle's lifetime (raw-window-handle 0.6.2
        // `borrowed.rs:202-209`), so `ns_view` is a live NSView while
        // `window` is borrowed, and we are on the main thread (checked
        // above), as NSView requires. The reference is used only inside this
        // call.
        let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        // The display's maximum and exact period, read here on the main
        // thread (NSView, NSWindow and NSScreen are main-thread only). Ticks
        // keep them current afterwards.
        let screen = view
            .window()
            .and_then(|window| window.screen())
            .map(|screen| ScreenRates {
                maximum_frames_per_second: screen.maximumFramesPerSecond(),
                minimum_refresh_interval_s: screen.minimumRefreshInterval(),
                maximum_refresh_interval_s: screen.maximumRefreshInterval(),
            });
        let rate = Arc::new(RateFollower::new(screen));
        let target = LinkTarget::new(sink, Arc::clone(&rate));
        // SAFETY: LinkTarget implements `tick:`, whose single argument is
        // the CADisplayLink the selector passes.
        let link = unsafe { view.displayLinkWithTarget_selector(&target, sel!(tick:)) };
        link.setPaused(true);
        let link = Arc::new(SendLink(link));
        let delivery = DELIVERY;
        let added = Arc::clone(&link);
        delivery.run_loop().perform(move || {
            let run_loop = NSRunLoop::currentRunLoop();
            // SAFETY: this job runs on the delivery run loop's own thread,
            // so `run_loop` belongs to it; NSRunLoopCommonModes is a valid
            // mode.
            unsafe {
                added
                    .0
                    .addToRunLoop_forMode(&run_loop, NSRunLoopCommonModes)
            };
        });
        Ok(Self {
            link: Some(link),
            rate,
            delivery,
            control: RunState::default(),
        })
    }

    fn post(&self, job: impl FnOnce(&CADisplayLink) + Send + 'static) {
        let Some(link) = self.link.clone() else {
            return;
        };
        self.delivery.run_loop().perform(move || job(&link.0));
    }
}

impl VsyncSource for ViewDisplayLink {
    fn start(&mut self) {
        if let Some(paused) = self.control.request(true) {
            let rate = Arc::clone(&self.rate);
            self.post(move |link| {
                // The native-rate contract (ADR-047 O6): while the scheduler
                // wants frames, request the display's maximum.
                apply_range(link, rate.request());
                link.setPaused(paused);
            });
        }
    }

    /// Asks the delivery run loop to pause the link, and returns before it
    /// has.
    ///
    /// The link's callback runs on that run loop, so one already in flight
    /// there, or already due ahead of the pause, can still tick the sink
    /// after this returns; none does once the pause has run. Waiting for
    /// the pause would hold the caller (the link thread, with its registry
    /// locked) for a round trip to another thread. The late tick finds its
    /// sink: the link's target retains it until the `invalidate` that
    /// `Drop` posts, which runs after the pause.
    fn stop(&mut self) {
        if let Some(paused) = self.control.request(false) {
            self.post(move |link| link.setPaused(paused));
        }
    }

    fn is_running(&self) -> bool {
        self.control.is_running()
    }

    fn kind(&self) -> VsyncKind {
        VsyncKind::ViewDisplayLink
    }
}

impl Drop for ViewDisplayLink {
    fn drop(&mut self) {
        // `invalidate` removes the link from its run loop and releases the
        // target, and with it the sink. It is posted, not awaited, for the
        // reason `stop` gives; jobs run in order, so it follows the pause
        // of a link that was stopped first.
        //
        // The job takes this struct's reference, the last one once the
        // earlier jobs have run, so the link is released there, after its
        // `invalidate`, and never on the dropping thread while a job or a
        // callback still uses it on the run loop.
        if let Some(link) = self.link.take() {
            self.delivery
                .run_loop()
                .perform(move || link.0.invalidate());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use raw_window_handle::{AppKitWindowHandle, RawWindowHandle, WindowHandle};

    use super::{ViewDisplayLink, on_callback, tick_from_link_times};
    use crate::vsync::LinkError;
    use crate::vsync::macos::host_time::HostClock;
    use crate::vsync::rate::{RateFollower, RateRequest, ScreenRates};
    use crate::{Decision, FrameScheduler, LinkSink, LinkTick, SchedulerConfig, SchedulerEvent};

    struct NullSink;

    impl LinkSink for NullSink {
        fn tick(&self, _tick: LinkTick) {}
    }

    fn near(actual: Duration, expected: Duration) {
        let gap = actual.abs_diff(expected);
        assert!(gap < Duration::from_micros(1), "{actual:?} vs {expected:?}");
    }

    /// The link target's class registers: objc2 checks its ivars' layout
    /// there, and an ivar aligned past 8 bytes panics at a link's first
    /// install.
    #[test]
    fn the_link_target_class_registers_with_its_ivars() {
        use objc2_06::ClassType;
        let class = super::LinkTarget::class();
        assert!(class.instance_size() >= size_of::<super::TargetIvars>());
    }

    #[test]
    fn timestamps_map_through_the_host_clock() {
        let base = Instant::now();
        let clock = HostClock::from_pair(base, 100_000_000_000);
        let tick = tick_from_link_times(&clock, 100.010, 100.018_333, 0.016_667, false, || {
            Duration::from_nanos(8_333_333)
        });
        near(
            tick.timestamp.duration_since(base),
            Duration::from_millis(10),
        );
        near(tick.period, Duration::from_micros(8_333));
        assert_eq!(tick.target, tick.timestamp + tick.period);
    }

    #[test]
    fn a_target_at_or_before_the_timestamp_falls_back_to_the_duration() {
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        let tick = tick_from_link_times(&clock, 5.0, 5.0, 0.016_667, false, || {
            Duration::from_nanos(8_333_333)
        });
        near(tick.period, Duration::from_micros(16_667));
    }

    #[test]
    fn with_no_usable_period_the_tick_uses_the_native_period() {
        // A 240 Hz display's native period, from the link's RateFollower.
        let native = Duration::from_nanos(4_166_667);
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        let tick = tick_from_link_times(&clock, 5.0, 4.0, 0.0, false, || native);
        assert_eq!(tick.period, native);
    }

    /// A gap shorter than any supported display's period (2.5 ms, 400 Hz)
    /// is no cadence: the frame time stands in for it, where the scheduler
    /// would replace it with its 120 Hz default on a 75 Hz display.
    #[test]
    fn a_gap_under_the_400_hz_period_falls_back_to_the_duration() {
        let native = Duration::from_nanos(8_333_333);
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        // 2 ms: a 500 Hz cadence, past the 400 Hz ceiling.
        let tick = tick_from_link_times(&clock, 5.0, 5.002, 1.0 / 75.0, false, || native);
        near(tick.period, Duration::from_nanos(13_333_333));
        let tick = tick_from_link_times(&clock, 5.0, 5.0 + 1.0e-7, 1.0 / 75.0, false, || native);
        near(tick.period, Duration::from_nanos(13_333_333));
        // And a frame time that short is not one either.
        let tick = tick_from_link_times(&clock, 5.0, 5.0, 0.002, false, || native);
        assert_eq!(tick.period, native);
    }

    /// A link time no display could report must not panic: `tick:` runs
    /// inside a run-loop callout, where a panic aborts the process.
    #[test]
    fn an_absurd_link_time_falls_back_and_never_panics() {
        let native = Duration::from_nanos(4_166_667);
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        // Past what a `Duration` holds, and not finite.
        for target in [1.0e30, f64::INFINITY, f64::NAN] {
            let tick = tick_from_link_times(&clock, 5.0, target, 0.0, false, || native);
            assert_eq!(tick.period, native, "target {target}");
            assert_eq!(tick.target, tick.timestamp + native, "target {target}");
        }
        // A gap longer than any display's period (1 s) is not a cadence: the
        // frame time stands in.
        let tick = tick_from_link_times(&clock, 5.0, 15.0, 1.0 / 120.0, false, || native);
        near(tick.period, Duration::from_nanos(8_333_333));
        // And a frame time that long is not one either.
        let tick = tick_from_link_times(&clock, 5.0, 5.0, 10.0, false, || native);
        assert_eq!(tick.period, native);
    }

    /// The callback that sees a new display maximum still runs at the old
    /// request's cadence, and the range it re-requests applies from the
    /// next callback. Measured on the 120 Hz panel: a (75, 75, 75) request
    /// (left from the 75 Hz display) ticks at 60 Hz, with a gap of 1/60 s,
    /// and `duration` stays 1/120 s (docs/perf/v2-v1-display-link-spike.md,
    /// "Rate requests below the display's maximum").
    #[test]
    fn the_tick_that_re_requests_the_rate_reports_the_displays_frame_time() {
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        let native = Duration::from_nanos(8_333_333);
        let (timestamp, target, duration) = (5.0, 5.0 + 1.0 / 60.0, 1.0 / 120.0);
        let changed = tick_from_link_times(&clock, timestamp, target, duration, true, || native);
        near(changed.period, Duration::from_nanos(8_333_333));
        assert_eq!(changed.target, changed.timestamp + changed.period);
        // Every other tick keeps the link's cadence, so a link the OS runs
        // below its request still shows as one.
        let steady = tick_from_link_times(&clock, timestamp, target, duration, false, || native);
        near(steady.period, Duration::from_nanos(16_666_667));
    }

    /// The same move, through a callback: a link created on the 75 Hz
    /// display first ticks on the 120 Hz panel at the cadence of its old
    /// request. That callback re-requests the panel's maximum and reports
    /// its frame time. The next one keeps the link's cadence, so a link the
    /// OS runs below its request still shows as one.
    #[test]
    fn a_callback_on_a_faster_display_re_requests_its_maximum_once() {
        let external = ScreenRates {
            maximum_frames_per_second: 75,
            minimum_refresh_interval_s: 1.0 / 75.0,
            maximum_refresh_interval_s: 1.0 / 75.0,
        };
        let rate = RateFollower::new(Some(external));
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        let (moved, request) = on_callback(&rate, &clock, 5.0, 5.0 + 1.0 / 60.0, 1.0 / 120.0);
        assert_eq!(request, Some(RateRequest::native(Some(120))));
        near(moved.period, Duration::from_nanos(8_333_333));
        let (next, request) = on_callback(&rate, &clock, 5.1, 5.1 + 1.0 / 60.0, 1.0 / 120.0);
        assert_eq!(request, None, "the panel's maximum is already requested");
        near(next.period, Duration::from_nanos(16_666_667));
    }

    /// The same move, through the FrameScheduler. A tick that reported the
    /// stale 1/60 s would make the scheduler take the next callback, one
    /// panel refresh (8.3 ms) later, for the same slot and drop it: 60 Hz
    /// pacing for two refreshes, and one refresh with no slot.
    #[test]
    fn after_a_move_to_a_faster_display_the_next_refresh_gets_its_slot() {
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        let native = Duration::from_nanos(8_333_333);
        let first =
            tick_from_link_times(&clock, 5.0, 5.0 + 1.0 / 60.0, 1.0 / 120.0, true, || native);
        // The next callback, 8.3 ms later, already at the new range.
        let second =
            tick_from_link_times(&clock, 5.008_3, 5.016_633, 1.0 / 120.0, false, || native);
        // The scheduler still holds the 75 Hz display's period.
        let external = Duration::from_nanos(13_338_208);
        let mut scheduler = FrameScheduler::new(SchedulerConfig::for_period(external));
        scheduler.observe(SchedulerEvent::Link(first));
        scheduler.observe(SchedulerEvent::Link(second));
        let now = second.timestamp + Duration::from_micros(100);
        scheduler.observe(SchedulerEvent::Input {
            at: now,
            received: now,
            pointer: false,
        });
        let Decision::Produce(frame) = scheduler.step(now) else {
            panic!("input after the second tick produces at once");
        };
        assert_eq!(
            frame.info.begin, second.timestamp,
            "the second callback opened its own slot"
        );
    }

    /// S-02: a link the OS runs below the display's maximum (Low Power
    /// Mode, a thermal cap) ticks at its cadence, and the tick still
    /// carries the display's native period, which sizes the budgets.
    #[test]
    fn an_underclocked_callback_carries_the_native_period() {
        let panel = ScreenRates {
            maximum_frames_per_second: 120,
            minimum_refresh_interval_s: 1.0 / 120.0,
            maximum_refresh_interval_s: 1.0 / 120.0,
        };
        let rate = RateFollower::new(Some(panel));
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        let (tick, _) = on_callback(&rate, &clock, 5.0, 5.0 + 1.0 / 60.0, 1.0 / 120.0);
        near(tick.period, Duration::from_nanos(16_666_667));
        near(tick.native_period, Duration::from_nanos(8_333_333));
    }

    #[test]
    fn creating_off_the_main_thread_is_refused() {
        let refused = std::thread::spawn(|| {
            let sink: Arc<dyn LinkSink> = Arc::new(NullSink);
            // SAFETY: this deliberately breaks `borrow_raw`'s precondition:
            // a `WindowHandle`'s pointers must be valid and not dangling for
            // its lifetime (rwh `borrowed.rs:202-209` and `:224-228`), and a
            // dangling `NSView` pointer is not. It stays sound only because
            // `new` checks the thread first and returns `NotMainThread`
            // before it reads the handle, which is then dropped unused. If
            // `new` ever reads the view before that check, this test is
            // undefined behaviour.
            let window = unsafe {
                WindowHandle::borrow_raw(RawWindowHandle::AppKit(AppKitWindowHandle::new(
                    NonNull::dangling(),
                )))
            };
            ViewDisplayLink::new(window, sink).err()
        })
        .join()
        .expect("the probe thread finished");
        assert_eq!(refused, Some(LinkError::NotMainThread));
    }
}
