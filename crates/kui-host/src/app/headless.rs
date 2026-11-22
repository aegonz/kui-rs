//! A window loop stepped by hand, with no window and no GPU (`testing`).
//!
//! [`HeadlessLoop`] runs the window's [`WindowLoop`] over a UI core (the
//! [`StubCore`] by default) on a manual clock that moves one display
//! refresh at a time. The host's timing-check workloads
//! (`kui-render-bench ab`'s `host/` workloads) and tests step it over the
//! stub; the new core's headless harness (kui-app's `testing`) steps it
//! over a kui-core window ([`HeadlessLoop::with_core`]). One refresh:
//! 1. [`HeadlessLoop::next_refresh`] moves the clock to the next vsync;
//! 2. the caller sends the window events it scripts
//!    ([`HeadlessLoop::pointer_move`], [`HeadlessLoop::send`]);
//! 3. [`HeadlessLoop::refresh`] ([`HeadlessLoop::run_refresh`] on the stub)
//!    delivers the link's tick for that vsync and iterates the loop until
//!    it parks. Then it delivers each deadline the loop armed before the
//!    next vsync, as the link thread would, and iterates again after each
//!    one.
//!
//! The wake slot, the event channel and its coalescing drain, the frame
//! scheduler, the stage-cost join, the presented-time join, the display
//! depth and the learned latch reserve are the window's own code. Only the
//! surface and the link are fakes:
//! - The surface acquires at once and presents nothing. It numbers its
//!   drawables, and each drawable's exact presented reading arrives at the
//!   first vsync after its present call: a window that makes every
//!   refresh. It reports no GPU time. It acquires only to present, so
//!   [`HeadlessLoop::presents`] (its drawables so far) counts both.
//! - The link records what the loop asked of it. A tick comes every refresh,
//!   also after the loop stopped the link: [`LinkControl::stop`] allows a
//!   stray tick. The wake slot stores and counts it but wakes no one
//!   ([`WakeSlot::set_link_quiet`]): a window's idle loop sleeps through
//!   it, and the driver's iteration after it produces nothing.
//!
//! Nothing parks. The driver calls [`WindowLoop::iterate`] where the frame
//! thread would wait, so the wake slot's unpark and the thread switch are
//! not part of what it runs. Once warm, a refresh allocates nothing.
//!
//! The clock starts at a whole second of the process clock, and the wake
//! slot counts its offsets from there. On macOS (and other Unix) an
//! `Instant` is seconds and nanoseconds: adding a duration to it, or taking
//! one instant from another, runs a carry or borrow branch only when the
//! nanoseconds cross a second. From an origin at an arbitrary point of its
//! second, how often that happens followed the point: the idle tick read
//! 1,102 to 1,129 instructions a refresh, a sawtooth with a period of one
//! second of wall time, wherever the run started. From a whole second the
//! idle tick reads one count in nearly every run, and the pointer frame
//! stays within about 0.02 % in nearly every run (kui-frame's own timing
//! epoch is not aligned). A run that takes kernel work, under load, reads
//! higher, with its cycle count.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::link_thread::LinkControl;
use kui_frame::{Clock, LinkSink, LinkTick, ManualClock, SlotOutcome};
use parking_lot::Mutex;

use super::stub_core::StubCore;
use super::wake::{WakeReason, WakeSlot};
use super::window_loop::{Iteration, Present, UiCore, WindowLoop, WindowLoopParts};
use crate::event::{QueueWaker, WindowEvent, WindowEventTx, create_window_channel};
use crate::graphics::GpuCostSample;
use crate::graphics::surface::{DrawablePresented, Presentation};
use crate::input::{EventTimestamp, InputEvent};

/// Iterations one wake may take before the loop parks. A loop takes two
/// (a frame, then the park); more means it does not park.
const MAX_ITERATIONS: u32 = 8;

/// Deadlines one refresh may fire. A loop arms one or two in a refresh;
/// more means it re-arms without end.
const MAX_DEADLINES: u32 = 8;

/// Presented readings waiting for their vsync. The loop presents at most
/// one frame a refresh and each reading arrives one refresh later, so one
/// waits at a time.
const READINGS: usize = 4;

/// A window loop on a UI core (the stub by default), a fake surface and a
/// fake link, stepped one refresh at a time. See the module doc.
pub struct HeadlessLoop<U = StubCore>
where
    U: UiCore<()>,
{
    clock: Arc<ManualClock>,
    link: Arc<Mutex<LinkLog>>,
    events: WindowEventTx,
    window_loop: WindowLoop<U, HeadlessSurface>,
    period: Duration,
    /// The vsync the clock moved to last.
    vsync: Instant,
}

impl HeadlessLoop<StubCore> {
    /// A visible window refreshing every `period`, whose core asks for no
    /// frame of its own. The clock stands at its first vsync; the loop has
    /// not run.
    pub fn new(period: Duration) -> Self {
        Self::with_core(period, |_| StubCore::new())
    }

    /// [`Self::refresh`], counting the frames the stub saw presented.
    /// Returns the frames presented.
    ///
    /// Out of line, as [`Self::pointer_move`] is: the host's timing
    /// workloads call both from one closure, and inlining them grows the
    /// closure out of its caller, a call more per measured refresh.
    ///
    /// # Panics
    ///
    /// When the loop ends, does not park, or arms deadlines without end.
    #[inline(never)]
    pub fn run_refresh(&mut self) -> u64 {
        let before = self.core().presented_calls();
        self.refresh();
        self.core().presented_calls() - before
    }
}

impl<U> HeadlessLoop<U>
where
    U: UiCore<()>,
{
    /// A visible window refreshing every `period`, on the core `make`
    /// returns from the window's wake slot (a core whose cells wake the
    /// window signals it). The clock stands at its first vsync; the loop
    /// has not run.
    pub fn with_core(period: Duration, make: impl FnOnce(&Arc<WakeSlot>) -> U) -> Self {
        let origin = whole_second_after(Instant::now());
        let clock = Arc::new(ManualClock::new(origin));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::with_origin(origin);
        let (events, events_rx) = create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        let core = make(&wake);
        let window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core,
                presenter: HeadlessSurface {
                    clock: Arc::clone(&clock),
                    origin,
                    period,
                    next_drawable: 1,
                    readings: [None; READINGS],
                },
                wake,
                events: events_rx,
                link: Box::new(HeadlessLink(Arc::clone(&link))),
                period,
                occluded: false,
                // The headless workloads keep the scheduler's slots.
                display: None,
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        );
        Self {
            clock,
            link,
            events,
            window_loop,
            period,
            vsync: origin,
        }
    }

    /// Record the loop's frames and wakes in `timings` (`metrics`).
    #[cfg(feature = "metrics")]
    #[must_use]
    pub fn with_timings(self, timings: Arc<crate::metrics::window_timings::WindowTimings>) -> Self {
        Self {
            window_loop: self.window_loop.with_timings(timings),
            ..self
        }
    }

    /// The display's refresh period.
    pub const fn period(&self) -> Duration {
        self.period
    }

    /// The clock's reading.
    pub fn now(&self) -> Instant {
        self.clock.now()
    }

    /// The core: on the stub, what the loop asked of it so far.
    pub const fn core(&self) -> &U {
        self.window_loop.core()
    }

    /// The core, to change between refreshes (on the stub, what it asks
    /// for: [`StubCore::set_next_wake`]).
    pub const fn core_mut(&mut self) -> &mut U {
        self.window_loop.core_mut()
    }

    /// The window's wake slot, which a core's own wakes signal.
    pub const fn wake(&self) -> &Arc<WakeSlot> {
        self.window_loop.wake()
    }

    /// Frames the surface presented so far. It acquires a drawable only to
    /// present it, so this is also its acquires.
    pub const fn presents(&self) -> u64 {
        self.window_loop.presenter().next_drawable - 1
    }

    /// Whether the loop keeps its link running.
    pub fn link_running(&self) -> bool {
        self.link.lock().running
    }

    /// The deadline the loop armed on its link, if any.
    pub fn armed(&self) -> Option<Instant> {
        self.link.lock().armed
    }

    /// Move the clock to the next vsync.
    pub fn next_refresh(&mut self) {
        self.vsync += self.period;
        self.clock.set(self.vsync);
    }

    /// Send the window a pointer move to (`x`, `y`), stamped with the
    /// clock's reading, as the main thread does.
    ///
    /// # Panics
    ///
    /// When the window's channel refuses it: the loop ended.
    #[inline(never)]
    pub fn pointer_move(&self, x: f32, y: f32) {
        let now = self.clock.now();
        let timestamp = EventTimestamp::new(now, now, 0);
        let sent = self.events.send(WindowEvent::Input(InputEvent::MouseMoved {
            x,
            y,
            timestamp,
        }));
        assert!(sent.is_ok(), "the window's channel refused a pointer move");
    }

    /// Send the window `event`, as the main thread does.
    ///
    /// # Panics
    ///
    /// When the window's channel refuses it: the loop ended.
    pub fn send(&self, event: WindowEvent) {
        assert!(
            self.events.send(event).is_ok(),
            "the window's channel refused an event"
        );
    }

    /// Deliver the link's tick for the current vsync, iterate until the
    /// loop parks, then deliver each deadline it armed before the next
    /// vsync, iterating after each.
    ///
    /// # Panics
    ///
    /// When the loop ends, does not park, or arms deadlines without end.
    #[inline]
    pub fn refresh(&mut self) {
        self.window_loop.wake().tick(LinkTick {
            timestamp: self.vsync,
            target: self.vsync + self.period,
            period: self.period,
            native_period: self.period,
        });
        self.settle();
        let next = self.vsync + self.period;
        let mut fired = 0;
        while let Some(at) = self.take_armed_before(next) {
            fired += 1;
            assert!(
                fired <= MAX_DEADLINES,
                "the window loop armed more than {MAX_DEADLINES} deadlines in one refresh"
            );
            self.clock.set(at.max(self.clock.now()));
            self.window_loop.wake().deadline(at);
            self.settle();
        }
    }

    /// The next wake of the window's parked thread by `at`, on a clock with
    /// no refresh ticks (a covered window's link is stopped): at once when
    /// a wake bit is pending (a feed's data, an inbox filling up, a
    /// sent event), else when the armed deadline comes due by `at` (the
    /// clock moves to it and the link thread fires it). The loop iterates
    /// until it parks. Returns the reasons pending at the wake, or `None`,
    /// with the clock moved to `at`, when nothing wakes it by then. A
    /// test's feed pushes between two calls, at the instants it scripts.
    /// The refreshes after it go on from the last vsync at or before the
    /// clock.
    ///
    /// # Panics
    ///
    /// When the loop ends or does not park.
    pub fn wake_once(&mut self, at: Instant) -> Option<WakeReason> {
        if self.window_loop.wake().pending().is_empty() {
            let due = {
                let mut link = self.link.lock();
                let due = link.armed.filter(|due| *due <= at);
                if due.is_some() {
                    link.armed = None;
                }
                due
            };
            let Some(due) = due else {
                self.clock.set(at.max(self.clock.now()));
                self.follow_clock();
                return None;
            };
            self.clock.set(due.max(self.clock.now()));
            self.window_loop.wake().deadline(due);
        }
        let reasons = self.window_loop.wake().pending();
        self.settle();
        self.follow_clock();
        Some(reasons)
    }

    /// Move the vsync up to the clock: the last one at or before it.
    fn follow_clock(&mut self) {
        let behind = self.clock.now().saturating_duration_since(self.vsync);
        let refreshes = behind.as_nanos() / self.period.as_nanos().max(1);
        self.vsync += self.period * u32::try_from(refreshes).unwrap_or(u32::MAX);
    }

    /// [`Self::wake_once`] until nothing wakes the thread by `at`. Returns
    /// the wakes.
    ///
    /// # Panics
    ///
    /// When the loop ends, does not park, or wakes a million times.
    pub fn run_until(&mut self, at: Instant) -> u32 {
        let mut wakes = 0;
        while self.wake_once(at).is_some() {
            wakes += 1;
            assert!(wakes < 1_000_000, "the window loop woke without end");
        }
        wakes
    }

    /// The armed deadline, when it comes due before `next`; the link
    /// thread drops a deadline it fires.
    fn take_armed_before(&self, next: Instant) -> Option<Instant> {
        let mut link = self.link.lock();
        let at = link.armed.filter(|at| *at < next)?;
        link.armed = None;
        Some(at)
    }

    /// Iterate until the loop parks.
    fn settle(&mut self) {
        for _ in 0..MAX_ITERATIONS {
            match self.window_loop.iterate() {
                Iteration::Park => return,
                Iteration::Again => {}
                Iteration::End => panic!("the window loop ended"),
            }
        }
        panic!("the window loop did not park in {MAX_ITERATIONS} iterations");
    }
}

/// The first whole second of the process clock at or after `now`, read
/// from std's `Debug` of an `Instant` (`Instant { tv_sec: .., tv_nsec: ..
/// }` on Unix), the only place std shows an instant's nanoseconds; `now`
/// itself where that text does not name them (another platform, or a std
/// that prints it otherwise). It allocates the text once.
fn whole_second_after(now: Instant) -> Instant {
    const NANOS_PER_SEC: u64 = 1_000_000_000;
    let text = format!("{now:?}");
    let nanos = text
        .split("tv_nsec: ")
        .nth(1)
        .and_then(|rest| rest.trim_end_matches(" }").parse::<u64>().ok())
        .filter(|nanos| *nanos < NANOS_PER_SEC);
    nanos.map_or(now, |nanos| {
        now + Duration::from_nanos((NANOS_PER_SEC - nanos) % NANOS_PER_SEC)
    })
}

/// What the loop asked of its link.
#[derive(Debug, Default)]
struct LinkLog {
    running: bool,
    armed: Option<Instant>,
}

/// The fake link: it records what the loop asks; the driver ticks and
/// fires its deadlines.
struct HeadlessLink(Arc<Mutex<LinkLog>>);

impl LinkControl for HeadlessLink {
    fn start(&self) {
        self.0.lock().running = true;
    }

    fn stop(&self) {
        self.0.lock().running = false;
    }

    fn arm_deadline(&self, at: Instant) {
        self.0.lock().armed = Some(at);
    }

    fn disarm_deadline(&self) {
        self.0.lock().armed = None;
    }

    fn set_period(&self, _period: Duration) {}
}

/// The driver's clock, shared with the loop and the surface.
struct SharedClock(Arc<ManualClock>);

impl Clock for SharedClock {
    fn now(&self) -> Instant {
        self.0.now()
    }
}

/// The fake surface: acquires at once, presents nothing, and reads each
/// drawable presented at the first vsync after its present call.
struct HeadlessSurface {
    clock: Arc<ManualClock>,
    /// The vsync grid's origin: the clock's.
    origin: Instant,
    period: Duration,
    next_drawable: u64,
    /// Readings not yet reported; a reading with no free place is lost.
    readings: [Option<DrawablePresented>; READINGS],
}

impl HeadlessSurface {
    /// The first vsync after `at`. In `u64` nanoseconds (584 years): a
    /// 128-bit division would be a library call in every measured frame.
    fn vsync_after(&self, at: Instant) -> Instant {
        let nanos = |span: Duration| u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        let period = nanos(self.period).max(1);
        let refreshes = nanos(at.saturating_duration_since(self.origin)) / period + 1;
        self.origin + Duration::from_nanos(refreshes.saturating_mul(period))
    }
}

impl Present for HeadlessSurface {
    type Target = ();

    fn acquire(&mut self) -> Result<(), SlotOutcome> {
        Ok(())
    }

    fn present(
        &mut self,
        _frame_id: Option<u64>,
        _call_at: Option<Instant>,
        encode: impl FnOnce(&mut ()),
    ) -> Result<Presentation, SlotOutcome> {
        encode(&mut ());
        let at = self.clock.now();
        let drawable_id = self.next_drawable;
        self.next_drawable += 1;
        let reading = DrawablePresented {
            drawable_id,
            at: Some(self.vsync_after(at)),
            discarded: false,
        };
        if let Some(slot) = self.readings.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(reading);
        }
        Ok(Presentation {
            encoded: at,
            submitted: at,
            ready: at,
            present_called: at,
            drawable_id: Some(drawable_id),
            gpu_cost: GpuCostSample::Unmeasured,
            gpu_newest: None,
        })
    }

    fn drop_acquired(&mut self) {}

    fn resize(&mut self, _width: u32, _height: u32) {}

    fn frame_latency(&self) -> u32 {
        1
    }

    fn gpu_done(&self) -> &[crate::graphics::FrameGpuCost] {
        &[]
    }

    fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) {
        let now = self.clock.now();
        for slot in &mut self.readings {
            if let Some(reading) = slot.filter(|r| r.at.is_some_and(|at| at <= now)) {
                *slot = None;
                each(reading);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use kui_frame::ControlFlow;

    use super::*;

    const PERIOD: Duration = Duration::from_micros(8_333);

    /// The clock starts at a whole second, which std's text of it shows
    /// (where it does not, the instruction counts follow the start's place
    /// in its second again: this fails first).
    #[test]
    fn the_clock_starts_at_a_whole_second() {
        let headless = HeadlessLoop::new(PERIOD);
        let text = format!("{:?}", headless.now());
        assert!(text.ends_with("tv_nsec: 0 }"), "{text}");
        let later = whole_second_after(headless.now() + Duration::from_nanos(1));
        assert_eq!(later - headless.now(), Duration::from_secs(1));
    }

    /// A loop whose first frame is presented and whose link has stopped.
    fn idle_loop() -> HeadlessLoop {
        let mut headless = HeadlessLoop::new(PERIOD);
        for _ in 0..8 {
            headless.next_refresh();
            headless.run_refresh();
        }
        headless
    }

    /// With nothing to draw, a tick costs one iteration: no frame, and the
    /// link the loop stopped stays stopped.
    #[test]
    fn an_idle_refresh_presents_nothing() {
        let mut headless = idle_loop();
        assert_eq!(headless.core().presented_calls(), 1, "the first frame");
        assert!(!headless.link_running(), "two idle slots stop the link");
        for _ in 0..16 {
            headless.next_refresh();
            assert_eq!(headless.run_refresh(), 0);
        }
        assert_eq!(headless.core().built(), 1, "nothing was built");
        assert!(!headless.link_running());
        assert_eq!(headless.armed(), None, "an idle loop arms nothing");
    }

    /// One pointer move a refresh: each move reaches the core and is one
    /// frame, and the frame's presented reading reaches the core at the
    /// next vsync, under its frame.
    #[test]
    fn a_pointer_move_a_refresh_is_a_frame_a_refresh() {
        let mut headless = idle_loop();
        let events = headless.core().events();
        let frames = headless.core().presented_calls();
        for x in 0..16_u16 {
            headless.next_refresh();
            headless.pointer_move(f32::from(x), 0.0);
            assert_eq!(headless.run_refresh(), 1, "move {x}");
            assert!(headless.link_running(), "input restarts the link");
        }
        assert_eq!(headless.core().events(), events + 16);
        let newest = frames + 16;
        assert_eq!(headless.core().presented_calls(), newest);
        assert_eq!(headless.presents(), newest, "the surface's own count");
        // The newest frame's reading arrives at the next vsync.
        let vsync = headless.now() + PERIOD;
        headless.next_refresh();
        headless.run_refresh();
        assert_eq!(
            headless.core().last_presented(),
            Some((newest, Some(vsync)))
        );
    }

    /// A deadline the loop arms inside a refresh is delivered within it: a
    /// core that asks for a frame half a refresh on gets it then.
    #[test]
    fn a_deadline_inside_the_refresh_is_delivered() {
        let mut headless = idle_loop();
        headless.next_refresh();
        let at = headless.now() + PERIOD / 2;
        headless
            .core_mut()
            .set_next_wake(ControlFlow::WaitUntil(at));
        assert_eq!(headless.run_refresh(), 1, "the frame came in this refresh");
        assert!(headless.now() >= at, "at the deadline, not at the tick");
    }
}
