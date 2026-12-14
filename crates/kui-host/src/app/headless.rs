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
//! depth and the learned latch reserve are the window's own code, and on a
//! paced loop ([`HeadlessLoop::paced`]) the pacer too. Only the surface and
//! the link are fakes:
//! - The surface acquires at once and presents nothing. It numbers its
//!   drawables, and each drawable's exact presented reading arrives at the
//!   first vsync after its present call: a window that makes every
//!   refresh. With a glass depth ([`HeadlessLoop::with_glass_depth`]) it
//!   arrives that many refreshes later, and never before the refresh after
//!   the previous drawable's, as a display's queue shows one drawable a
//!   refresh in order: the displays' floors (F-451). It acquires only to
//!   present, so [`HeadlessLoop::presents`]
//!   (its drawables so far) counts both. A paced frame's present call is
//!   held to the pacer's instant: the clock moves to it, as the surface's
//!   pace wait sleeps until it. (On the stub core a frame takes no time on
//!   the manual clock, so the pacer starts it at its call instant and the
//!   hold has nothing to wait.) On a paced loop each frame's GPU work ends
//!   a fixed GPU time after its submit, and each present, after its call,
//!   finds every earlier frame whose end has come, never itself, as the
//!   surface's GPU-end ring reads the earlier frames' ends after the
//!   present call and leaves a frame's own end to a later frame; elsewhere
//!   the surface reports no GPU time.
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
use kui_frame::{Clock, LinkSink, LinkTick, ManualClock, PaceDisplay, RefreshKind, SlotOutcome};
use parking_lot::Mutex;

use super::pace_wait::flush_room;
use super::stub_core::StubCore;
use super::wake::{WakeReason, WakeSlot};
use super::window_loop::{Iteration, Present, UiCore, WindowLoop, WindowLoopParts};
use crate::event::{QueueWaker, WindowEvent, WindowEventTx, create_window_channel};
use crate::graphics::prewarm::{PrewarmLatch, WindowPrewarm};
use crate::graphics::surface::{DrawablePresented, Presentation};
use crate::graphics::{FrameGpuCost, GpuCostSample};
use crate::input::{EventTimestamp, InputEvent};

/// Iterations one wake may take before the loop parks. A loop takes two
/// (a frame, then the park); more means it does not park.
const MAX_ITERATIONS: u32 = 8;

/// Deadlines one refresh may fire. A loop arms one or two in a refresh;
/// more means it re-arms without end.
const MAX_DEADLINES: u32 = 8;

/// Presented readings waiting for their vsync, in present order. The loop
/// presents at most one frame a refresh and each reading arrives one
/// refresh later, so one waits at a time; at a glass depth of `n`, `n + 1`
/// wait. A power of two: the ring's index wraps by a mask.
const READINGS: usize = 8;

/// Frames on the GPU a paced surface tracks: each present finds the frames
/// before it done.
const GPU_PENDING: usize = 4;

/// The deepest glass depth [`HeadlessLoop::with_glass_depth`] takes.
///
/// At depth `n` a frame a refresh leaves `n + 1` readings waiting, and a
/// queue the pacer has not drained yet one more, within `READINGS`.
pub const MAX_GLASS_DEPTH: u32 = READINGS as u32 - 2;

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
    /// Whether the loop was built paced ([`HeadlessLoop::paced`]), so a
    /// present call can hold the clock past a vsync.
    paced: bool,
    /// The loop's reads of its clock so far (`metrics`).
    #[cfg(feature = "metrics")]
    reads: Arc<std::sync::atomic::AtomicU64>,
}

impl HeadlessLoop<StubCore> {
    /// A visible window refreshing every `period`, whose core asks for no
    /// frame of its own. The clock stands at its first vsync; the loop has
    /// not run.
    pub fn new(period: Duration) -> Self {
        Self::with_core(period, |_| StubCore::new())
    }

    /// A visible window on an adaptive-rate display refreshing every
    /// `period` (the built-in panel's kind), so every frame is paced, whose
    /// frames each take `gpu` on the GPU, on a stub that, as the product's
    /// core, keeps no note of the pacer's readings
    /// ([`StubCore::without_pace_notes`]). The clock stands at its first
    /// vsync; the loop has not run.
    pub fn paced(period: Duration, gpu: Duration) -> Self {
        Self::paced_with_core(period, gpu, |_| StubCore::new().without_pace_notes())
    }

    /// [`Self::paced`] with a GPU pre-warm (F-841) that warms every frame:
    /// the link runs its hook as a start is marked, with a buffer always
    /// ready, so each frame is told warm at its start. No GPU work is done.
    /// What runs of the product is its latch and the loop's side of it.
    pub fn paced_prewarmed(period: Duration, gpu: Duration) -> Self {
        let latch = Arc::new(PrewarmLatch::new());
        let display = display(period, RefreshKind::Adaptive);
        let mut headless = Self::build(period, Some((display, gpu)), Some(&latch), |_| {
            StubCore::new().without_pace_notes()
        });
        headless.window_loop = headless
            .window_loop
            .with_prewarm(WindowPrewarm::with_latch(latch));
        headless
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
        Self::build(period, None, None, make)
    }

    /// [`HeadlessLoop::paced`] on the core `make` returns.
    pub fn paced_with_core(
        period: Duration,
        gpu: Duration,
        make: impl FnOnce(&Arc<WakeSlot>) -> U,
    ) -> Self {
        Self::paced_display_with_core(period, RefreshKind::Adaptive, gpu, make)
    }

    /// [`HeadlessLoop::paced_with_core`] on a display of `kind`: a fixed-rate
    /// one (the 165 Hz DELL, the 75 Hz LG) or an adaptive-rate one (the
    /// built-in panel).
    pub fn paced_display_with_core(
        period: Duration,
        kind: RefreshKind,
        gpu: Duration,
        make: impl FnOnce(&Arc<WakeSlot>) -> U,
    ) -> Self {
        let display = display(period, kind);
        Self::build(period, Some((display, gpu)), None, make)
    }

    /// A loop paced on `paced`'s display, its frames taking its GPU time,
    /// or on the scheduler's slots with no GPU time. Its link commits each
    /// marked start on `latch`, if one is given.
    fn build(
        period: Duration,
        paced: Option<(PaceDisplay, Duration)>,
        latch: Option<&Arc<PrewarmLatch>>,
        make: impl FnOnce(&Arc<WakeSlot>) -> U,
    ) -> Self {
        // The pacer's stamps count from the timing epoch: take it before
        // the clock's origin, which comes after it.
        kui_frame::timings::timing_epoch();
        let origin = whole_second_after(Instant::now());
        let clock = Arc::new(ManualClock::new(origin));
        #[cfg(feature = "metrics")]
        let reads = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::with_origin(origin);
        let (events, events_rx) = create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        let core = make(&wake);
        let control = HeadlessLink(Arc::clone(&link));
        let control: Box<dyn LinkControl> = match latch {
            None => Box::new(control),
            Some(latch) => Box::new(WarmingLink {
                link: control,
                latch: Arc::clone(latch),
            }),
        };
        let window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core,
                presenter: HeadlessSurface::new(
                    Arc::clone(&clock),
                    origin,
                    period,
                    paced.map(|(_, gpu)| Box::new(GpuEnds::new(gpu))),
                ),
                wake,
                events: events_rx,
                link: control,
                period,
                occluded: false,
                // Paced on the display; unpaced, the scheduler's slots.
                display: paced.map(|(display, _)| display),
                max_drawable_px: None,
                // On, for the loops given a pre-warm
                // ([`Self::with_never_warming_prewarm`],
                // [`HeadlessLoop::paced_prewarmed`]); with none it does
                // nothing.
                gpu_prewarm: kui_frame::GpuPrewarm::On,
            },
            Box::new(SharedClock {
                clock: Arc::clone(&clock),
                #[cfg(feature = "metrics")]
                reads: Arc::clone(&reads),
            }),
        );
        Self {
            clock,
            link,
            events,
            window_loop,
            period,
            vsync: origin,
            paced: paced.is_some(),
            #[cfg(feature = "metrics")]
            reads,
        }
    }

    /// Each drawable reaches the glass `depth` refreshes after the first
    /// vsync after its present call, and never before the refresh after the
    /// previous one's: a display whose frames land `depth` refreshes behind
    /// the ones they are called for (the 120 Hz panel's floor is 2, the DELL's
    /// and the LG's 1), and whose queue shows one drawable a refresh in order.
    /// A depth set below the queue's takes effect as the queue drains (a
    /// frame the pacer skips). Without it the surface reads each drawable at
    /// the first vsync after its call, two calls in one refresh at one vsync.
    /// The surface's acquire never waits, so a queue never holds a frame's
    /// drawable back (the pacer's rule 7 never moves a frame here).
    ///
    /// # Panics
    ///
    /// When `depth` is over [`MAX_GLASS_DEPTH`]: more readings would wait
    /// than the surface holds, and it would drop them.
    #[must_use]
    pub fn with_glass_depth(mut self, depth: u32) -> Self {
        self.set_glass_depth(depth);
        self
    }

    /// [`Self::with_glass_depth`] from the next present on, mid-run.
    ///
    /// # Panics
    ///
    /// When `depth` is over [`MAX_GLASS_DEPTH`].
    pub fn set_glass_depth(&mut self, depth: u32) {
        assert!(
            depth <= MAX_GLASS_DEPTH,
            "a glass depth of {depth} is over the surface's {MAX_GLASS_DEPTH}"
        );
        self.window_loop.presenter_mut().glass_depth = Some(depth);
    }

    /// From the next present on, each paced frame takes `gpu` on the GPU:
    /// the frames already submitted keep their ends, and report the new
    /// time when a present finds them done. The unpaced surface reports no
    /// GPU time: nothing changes there.
    pub fn set_gpu_time(&mut self, gpu: Duration) {
        if let Some(ends) = self.window_loop.presenter_mut().gpu.as_deref_mut() {
            ends.cost = gpu;
        }
    }

    /// The loop's reads of its clock so far (`metrics`): its own, not the
    /// fake surface's or the driver's.
    #[cfg(feature = "metrics")]
    pub fn clock_reads(&self) -> u64 {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Set the opening screen's maximum drawable size in device pixels.
    #[must_use]
    pub fn with_max_drawable_px(mut self, max_drawable_px: Option<(u32, u32)>) -> Self {
        self.window_loop = self.window_loop.with_max_drawable_px(max_drawable_px);
        self
    }

    /// The screen's maximum drawable size in device pixels as last reported at
    /// open or by [`WindowEvent::DisplayChanged`].
    pub const fn max_drawable_px(&self) -> Option<(u32, u32)> {
        self.window_loop.max_drawable_px()
    }

    /// Seed the loop's initial OS motion/power activity flags (`F-219`).
    #[must_use]
    pub fn with_activity_flags(mut self, reduce_motion: bool, low_power: bool) -> Self {
        self.window_loop = self
            .window_loop
            .with_activity_flags(reduce_motion, low_power);
        self
    }

    /// The loop's current [`kui_frame::ActivityState`].
    pub const fn activity(&self) -> kui_frame::ActivityState {
        self.window_loop.activity()
    }

    /// Give the loop a GPU pre-warm whose hook never runs (F-841): the
    /// headless link runs no hook, so every frame the loop arms one for
    /// starts unwarmed. The forced-miss control with no window: the
    /// pacer's side of a pre-warm that never warms
    /// ([`crate::graphics::prewarm::WindowPrewarm::never_warming`]).
    #[must_use]
    pub fn with_never_warming_prewarm(mut self) -> Self {
        self.window_loop = self
            .window_loop
            .with_prewarm(crate::graphics::prewarm::WindowPrewarm::never_warming());
        self
    }

    /// Deadlines the loop armed as a paced frame's start
    /// ([`LinkControl::arm_frame_start`]): with a pre-warm, each start it
    /// marked for the hook.
    pub fn marks(&self) -> u64 {
        self.link.lock().marks
    }

    /// The marked starts the link's hook committed for
    /// ([`HeadlessLoop::paced_prewarmed`]).
    pub fn warmed(&self) -> u64 {
        self.link.lock().warmed
    }

    /// What the loop's pre-warm counted (`metrics`).
    #[cfg(feature = "metrics")]
    pub fn prewarm_counts(&self) -> crate::graphics::prewarm::PrewarmCounts {
        self.window_loop.prewarm_counts()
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

    /// The scripted clock this loop runs on (for test harnesses that pair a
    /// wall-time source against the loop's [`ManualClock`]; MT-7b).
    pub const fn clock(&self) -> &Arc<ManualClock> {
        &self.clock
    }

    /// Jump the scripted clock forward by `by` without delivering ticks or
    /// intermediate deadlines (models sleep on platforms whose monotonic
    /// clock advances across sleep; MT-D4 §5.2 test 20).
    pub fn advance_clock(&mut self, by: Duration) {
        self.clock.advance(by);
        self.follow_clock();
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

    /// Deadlines the loop armed on its link so far. The loop sends no
    /// re-arm at the instant already armed, so this counts the times the
    /// deadline moved, or was armed again after a disarm or a fire.
    pub fn arms(&self) -> u64 {
        self.link.lock().arms
    }

    /// Calls the loop made on its link so far: starts, stops, arms,
    /// disarms and period changes. On a window each is a message to its
    /// link thread, under that thread's lock, so a loop that makes none
    /// takes no lock there.
    pub fn link_calls(&self) -> u64 {
        self.link.lock().calls
    }

    /// Move the clock to the next vsync (a paced present held past it
    /// keeps the clock where it is).
    pub fn next_refresh(&mut self) {
        self.vsync += self.period;
        // Only a paced present holds the clock past a vsync: the unpaced
        // loop does not read it.
        let at = if self.paced {
            self.vsync.max(self.clock.now())
        } else {
            self.vsync
        };
        self.clock.set(at);
    }

    /// Send the window a pointer move to (`x`, `y`), stamped with the
    /// clock's reading, as the main thread does.
    ///
    /// # Panics
    ///
    /// When the window's channel refuses it: the loop ended, or its queue
    /// is full.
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
    /// When the window's channel refuses it: the loop ended, or its queue
    /// is full.
    pub fn send(&self, event: WindowEvent) {
        assert!(
            self.events.send(event).is_ok(),
            "the window's channel refused an event"
        );
    }

    /// The display's refresh period changes to `period` (the window moved
    /// to another display, or this one changed mode): the window gets
    /// [`WindowEvent::FrameIntervalChanged`], and when `period` is nonzero
    /// the ticks, the vsyncs and the surface's readings are a `period` apart
    /// from the last vsync the clock moved to (a zero period reports no
    /// refresh period to the loop while keeping the headless link's physical
    /// vsync grid). Returns that vsync, the grid's origin. Out of the
    /// refresh path: a run with no change pays nothing for it.
    ///
    /// Under a glass depth, a drawable still in flight keeps its reading on
    /// the old grid, and the next one lands on the first new-grid vsync
    /// after it: the previous glass is snapped down to the new grid here,
    /// so the surface's "a refresh after the previous one" clamp stays on
    /// the new grid (F-620: a rate rise with a frame in flight read later
    /// frames off the new grid). A glass before the change's vsync is
    /// raised to it, which binds nothing: every later present is called at
    /// or after that vsync, so it reads a refresh after it at the least.
    ///
    /// # Panics
    ///
    /// As [`Self::send`].
    pub fn change_period(&mut self, period: Duration) -> Instant {
        let origin = if period.is_zero() {
            self.vsync
        } else {
            self.move_grid(period)
        };
        self.send(WindowEvent::FrameIntervalChanged { interval: period });
        origin
    }

    /// The window moved to `display` (`max_drawable_px` its maximum
    /// drawable size), as the main thread reports a move between screens:
    /// the window gets [`WindowEvent::DisplayChanged`], and when `display`
    /// reports a nonzero period the ticks, the vsyncs and the readings move
    /// to `display`'s period from the last vsync, as in
    /// [`Self::change_period`] (a zero period keeps the physical vsync
    /// grid). Returns that vsync.
    ///
    /// # Panics
    ///
    /// As [`Self::send`].
    pub fn change_display(
        &mut self,
        display: PaceDisplay,
        max_drawable_px: Option<(u32, u32)>,
    ) -> Instant {
        let period = Duration::from_nanos(display.period_ns);
        let origin = if period.is_zero() {
            self.vsync
        } else {
            self.move_grid(period)
        };
        self.send(WindowEvent::DisplayChanged {
            display,
            max_drawable_px,
        });
        origin
    }

    /// The window moves to `display`, whose vsyncs run every `period` from
    /// `phase` after the clock's reading on, whatever `display` reports: a
    /// display that reports no period (`period_ns == 0`) hides from the loop
    /// a grid that may differ from the old one in period and phase, and the
    /// loop learns it only from the ticks of its restarted link (F-650).
    /// The window gets [`WindowEvent::DisplayChanged`]; the ticks, the
    /// vsyncs and the readings move to the new grid as in
    /// [`Self::change_period`]. Returns the new grid's first vsync. Out of
    /// the refresh path.
    ///
    /// # Panics
    ///
    /// When `phase` is zero or over `period`, or as [`Self::send`].
    pub fn change_display_on_grid(
        &mut self,
        display: PaceDisplay,
        max_drawable_px: Option<(u32, u32)>,
        period: Duration,
        phase: Duration,
    ) -> Instant {
        assert!(
            !phase.is_zero() && phase <= period,
            "the new grid's first vsync is after the clock, within a period"
        );
        let origin = self.clock.now() + phase;
        // The grid counts from its last vsync at or before the clock, as
        // the clock's own vsync does.
        self.vsync = origin - period;
        self.move_grid_to(self.vsync, period);
        self.send(WindowEvent::DisplayChanged {
            display,
            max_drawable_px,
        });
        origin
    }

    /// The glass time of the newest drawable, under a glass depth
    /// ([`Self::with_glass_depth`]; depth 0 reads each at the first vsync
    /// after its present call): when it reached the display, as its reading
    /// will say. `None` before the first present under one.
    pub const fn last_glass(&self) -> Option<Instant> {
        self.window_loop.presenter().last_glass
    }

    /// Move the vsync grid to `period` from the last vsync (see
    /// [`Self::change_period`]). Returns that vsync.
    fn move_grid(&mut self, period: Duration) -> Instant {
        let origin = self.vsync;
        self.move_grid_to(origin, period);
        origin
    }

    /// Move the vsync grid to `period` from `origin`.
    fn move_grid_to(&mut self, origin: Instant, period: Duration) {
        self.period = period;
        let surface = self.window_loop.presenter_mut();
        surface.origin = origin;
        surface.period = period;
        if let Some(last) = surface.last_glass {
            let nanos = |span: Duration| u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
            let step = nanos(period).max(1);
            let refreshes = nanos(last.saturating_duration_since(origin)) / step;
            surface.last_glass = Some(origin + Duration::from_nanos(refreshes * step));
        }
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

/// A display of `kind` refreshing every `period`.
fn display(period: Duration, kind: RefreshKind) -> PaceDisplay {
    PaceDisplay {
        id: 1,
        period_ns: u64::try_from(period.as_nanos()).unwrap_or(u64::MAX),
        kind,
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
    arms: u64,
    /// Arms as a paced frame's start.
    marks: u64,
    /// Marked starts the hook committed for.
    warmed: u64,
    /// Every call the loop made on its link: each is a message to a real
    /// window's link thread, under its lock.
    calls: u64,
}

/// The fake link: it records what the loop asks; the driver ticks and
/// fires its deadlines.
struct HeadlessLink(Arc<Mutex<LinkLog>>);

impl LinkControl for HeadlessLink {
    fn start(&self) {
        let mut log = self.0.lock();
        log.running = true;
        log.calls += 1;
    }

    fn stop(&self) {
        let mut log = self.0.lock();
        log.running = false;
        log.calls += 1;
    }

    fn arm_deadline(&self, at: Instant) {
        let mut log = self.0.lock();
        log.armed = Some(at);
        log.arms += 1;
        log.calls += 1;
    }

    /// Armed as any deadline (a link thread with no hook), and counted.
    fn arm_frame_start(&self, at: Instant, _frame: u64) {
        let mut log = self.0.lock();
        log.armed = Some(at);
        log.arms += 1;
        log.marks += 1;
        log.calls += 1;
    }

    fn disarm_deadline(&self) {
        let mut log = self.0.lock();
        log.armed = None;
        log.calls += 1;
    }

    fn set_period(&self, _period: Duration) {
        self.0.lock().calls += 1;
    }
}

/// [`HeadlessLink`] with a pre-warm's hook, run as a start is marked: its
/// commit has ended before the loop goes on. A type of its own, so a loop
/// with no pre-warm runs none of it.
struct WarmingLink {
    link: HeadlessLink,
    latch: Arc<PrewarmLatch>,
}

impl LinkControl for WarmingLink {
    fn start(&self) {
        self.link.start();
    }

    fn stop(&self) {
        self.link.stop();
    }

    fn arm_deadline(&self, at: Instant) {
        self.link.arm_deadline(at);
    }

    fn arm_frame_start(&self, at: Instant, start: u64) {
        self.link.arm_frame_start(at, start);
        if self.latch.commit(start, || true) {
            self.link.0.lock().warmed += 1;
        }
    }

    fn disarm_deadline(&self) {
        self.link.disarm_deadline();
    }

    fn set_period(&self, period: Duration) {
        self.link.set_period(period);
    }
}

/// The driver's clock, shared with the loop and the surface. With
/// `metrics` it counts the loop's reads of it ([`HeadlessLoop::clock_reads`]),
/// a test's check that a change adds none to a frame; the timing check's
/// workloads build without `metrics`, so they run no count.
struct SharedClock {
    clock: Arc<ManualClock>,
    #[cfg(feature = "metrics")]
    reads: Arc<std::sync::atomic::AtomicU64>,
}

impl Clock for SharedClock {
    fn now(&self) -> Instant {
        #[cfg(feature = "metrics")]
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.clock.now()
    }
}

/// The fake surface: acquires at once, presents nothing, and reads each
/// drawable presented at the first vsync after its present call, or at its
/// glass depth behind the one before ([`HeadlessLoop::with_glass_depth`]).
struct HeadlessSurface {
    clock: Arc<ManualClock>,
    /// The vsync grid's origin: the clock's, or the vsync of the last
    /// period change ([`HeadlessLoop::change_period`]).
    origin: Instant,
    period: Duration,
    next_drawable: u64,
    /// Readings not yet reported, in present order (so in presented-time
    /// order): `readings[head..head + len]`, wrapping. A reading with no
    /// free place is lost.
    readings: [Option<DrawablePresented>; READINGS],
    head: usize,
    len: usize,
    /// The display's depth in refreshes, behind the first vsync after a
    /// call, when one is set; `None` reads each drawable at that vsync.
    glass_depth: Option<u32>,
    /// The previous drawable's glass, under a glass depth.
    last_glass: Option<Instant>,
    /// On a paced loop, its frames' GPU ends: boxed, their work out of
    /// line. The GPU cost a present returns is thus a run-time value on
    /// the unpaced surface too, as the real surface's is, and the window
    /// loop's handling of it runs on every frame; while the surface always
    /// returned none, it folded away (about 80 instructions of the unpaced
    /// pointer frame, F-339).
    gpu: Option<Box<GpuEnds>>,
    /// Failures a test plants, each taken once: in this crate's own tests
    /// only, so the host's timing workloads step the same surface as before.
    #[cfg(test)]
    fail: Fail,
    /// The thread's held wakes at the last present call: after the encode
    /// and the hold, just before the call (F-584: a frame's held wake goes
    /// out after its call, not between its encode and its call). In this
    /// crate's own tests only; they read it with `take()`, so a frame that
    /// made no call reads `None`, not an earlier frame's count.
    #[cfg(test)]
    held_at_call: Option<usize>,
}

/// A failure the next acquire, or the next present call, returns (F-584:
/// the window loop's held-wake exits). The present call fails before it
/// encodes or holds, as the window's surface does when it has no drawable.
#[cfg(test)]
#[derive(Debug, Default)]
struct Fail {
    acquire: Option<SlotOutcome>,
    present: Option<SlotOutcome>,
}

/// A paced surface's frames on the GPU, each taking a fixed time.
struct GpuEnds {
    /// Each frame's GPU time.
    cost: Duration,
    /// Frames presented whose GPU end no present has found yet, with their
    /// GPU ends; a frame with no free place is never found.
    pending: [Option<(u64, Instant)>; GPU_PENDING],
    /// What the last present found done, oldest first: `done[..done_len]`.
    done: [FrameGpuCost; GPU_PENDING],
    done_len: usize,
    /// Whether any present found a frame done: from then on each present's
    /// sample is fresh (its frames end on time).
    measured: bool,
}

impl GpuEnds {
    const fn new(cost: Duration) -> Self {
        Self {
            cost,
            pending: [None; GPU_PENDING],
            done: [FrameGpuCost {
                frame_id: 0,
                cost: Duration::ZERO,
                late_start: None,
            }; GPU_PENDING],
            done_len: 0,
            measured: false,
        }
    }

    /// Frame `frame_id`, submitted at `submitted`, has its present call
    /// held to `call_at` on `clock` (when that is still to come), then
    /// finds every earlier frame whose GPU end has come, oldest first, and
    /// leaves its own end to a later present, as the GPU-end ring does
    /// (`GpuCompletion::after_present_call`). Returns the call's instant,
    /// the sample and the newest frame found. Out of line: the unpaced
    /// surface's present adds one branch.
    #[inline(never)]
    fn present(
        &mut self,
        clock: &ManualClock,
        frame_id: Option<u64>,
        call_at: Option<Instant>,
        submitted: Instant,
    ) -> (Instant, GpuCostSample, Option<FrameGpuCost>) {
        let now = match call_at {
            Some(call) if call > submitted => {
                // The surface's hold wakes the thread's held wakes when it
                // has room (`PaceWait::until`); so does this one, before its
                // clock moves to the call.
                if kui_types::wake_defer::enabled() {
                    let left = call - submitted;
                    kui_types::wake_defer::flush_if(|held| flush_room(left, held));
                }
                clock.set(call);
                call
            }
            _ => submitted,
        };
        self.done_len = 0;
        // Frame ids rise, so the oldest pending frame ends first.
        while let Some(slot) = self
            .pending
            .iter_mut()
            .filter(|slot| slot.is_some_and(|(_, end)| end <= now))
            .min_by_key(|slot| slot.map(|(frame_id, _)| frame_id))
        {
            let (frame_id, _) = slot.take().expect("a pending frame");
            self.done[self.done_len] = FrameGpuCost {
                frame_id,
                cost: self.cost,
                late_start: None,
            };
            self.done_len += 1;
        }
        // This frame's own end, read by a later present.
        if let (Some(frame_id), Some(slot)) = (
            frame_id,
            self.pending.iter_mut().find(|slot| slot.is_none()),
        ) {
            *slot = Some((frame_id, submitted + self.cost));
        }
        self.measured |= self.done_len > 0;
        let newest = self.done().last().copied();
        let sample = if self.measured {
            GpuCostSample::Fresh(self.cost)
        } else {
            GpuCostSample::Unmeasured
        };
        (now, sample, newest)
    }

    fn done(&self) -> &[FrameGpuCost] {
        &self.done[..self.done_len]
    }
}

impl HeadlessSurface {
    /// A surface on `clock`'s vsync grid from `origin`, a refresh every
    /// `period`, its frames' GPU ends in `gpu` on a paced loop.
    fn new(
        clock: Arc<ManualClock>,
        origin: Instant,
        period: Duration,
        gpu: Option<Box<GpuEnds>>,
    ) -> Self {
        Self {
            clock,
            origin,
            period,
            next_drawable: 1,
            readings: [None; READINGS],
            head: 0,
            len: 0,
            glass_depth: None,
            last_glass: None,
            gpu,
            #[cfg(test)]
            fail: Fail::default(),
            #[cfg(test)]
            held_at_call: None,
        }
    }

    /// The first vsync after `at`. In `u64` nanoseconds (584 years): a
    /// 128-bit division would be a library call in every measured frame.
    fn vsync_after(&self, at: Instant) -> Instant {
        let nanos = |span: Duration| u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        let period = nanos(self.period).max(1);
        let refreshes = nanos(at.saturating_duration_since(self.origin)) / period + 1;
        self.origin + Duration::from_nanos(refreshes.saturating_mul(period))
    }

    /// Number the next drawable, its present called at `called`, and keep
    /// its reading. Returns its number.
    #[inline]
    fn drawable(&mut self, called: Instant) -> u64 {
        let drawable_id = self.next_drawable;
        self.next_drawable += 1;
        let mut glass = self.vsync_after(called);
        if let Some(depth) = self.glass_depth {
            glass += self.period * depth;
            if let Some(last) = self.last_glass {
                glass = glass.max(last + self.period);
            }
            self.last_glass = Some(glass);
        }
        let reading = DrawablePresented {
            drawable_id,
            at: Some(glass),
            discarded: false,
        };
        if self.len < READINGS {
            self.readings[(self.head + self.len) % READINGS] = Some(reading);
            self.len += 1;
        }
        drawable_id
    }
}

impl Present for HeadlessSurface {
    type Target = ();

    fn acquire(&mut self) -> Result<(), SlotOutcome> {
        #[cfg(test)]
        if let Some(outcome) = self.fail.acquire.take() {
            return Err(outcome);
        }
        Ok(())
    }

    fn present(
        &mut self,
        frame_id: Option<u64>,
        call_at: Option<Instant>,
        encode: impl FnOnce(&mut ()),
    ) -> Result<Presentation, SlotOutcome> {
        #[cfg(test)]
        if let Some(outcome) = self.fail.present.take() {
            return Err(outcome);
        }
        encode(&mut ());
        let submitted = self.clock.now();
        let (at, gpu_cost, gpu_newest) = match self.gpu.as_deref_mut() {
            None => (submitted, GpuCostSample::Unmeasured, None),
            Some(gpu) => gpu.present(&self.clock, frame_id, call_at, submitted),
        };
        #[cfg(test)]
        {
            self.held_at_call = Some(kui_types::wake_defer::counts().held);
        }
        let drawable_id = self.drawable(at);
        Ok(Presentation {
            encoded: submitted,
            submitted,
            ready: submitted,
            present_called: at,
            drawable_id: Some(drawable_id),
            gpu_cost,
            gpu_newest,
        })
    }

    fn drop_acquired(&mut self) {}

    fn resize(&mut self, _width: u32, _height: u32) {}

    fn frame_latency(&self) -> u32 {
        1
    }

    fn gpu_done(&self) -> &[FrameGpuCost] {
        self.gpu.as_deref().map_or(&[], GpuEnds::done)
    }

    /// The readings due by now, oldest first: the pacer's grid ignores a
    /// presented time older than the last it read.
    fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) {
        let now = self.clock.now();
        while self.len > 0 {
            let slot = &mut self.readings[self.head];
            let Some(reading) = slot.filter(|r| r.at.is_some_and(|at| at <= now)) else {
                return;
            };
            *slot = None;
            self.head = (self.head + 1) % READINGS;
            self.len -= 1;
            each(reading);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Wake, Waker};

    use kui_frame::timings::{FrameStage, FrameTimings, instant_from_stamp_ns};
    use kui_frame::{ControlFlow, Landing, PaceStart};
    use kui_types::wake_defer;

    use super::*;
    use crate::app::window_loop::{BuildOutcome, FrameContext};
    use crate::graphics::prewarm::HOOK_LEAD;
    #[cfg(feature = "metrics")]
    use crate::graphics::prewarm::Unwarmed;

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

    /// Each frame's GPU time on the paced loops below.
    const GPU: Duration = Duration::from_millis(1);

    /// A paced loop on a stub that keeps the pacer's notes, warmed up: its
    /// first frame presented, its link stopped.
    fn paced_loop() -> HeadlessLoop {
        let mut headless = HeadlessLoop::paced_with_core(PERIOD, GPU, |_| StubCore::new());
        for _ in 0..8 {
            headless.next_refresh();
            headless.run_refresh();
        }
        headless
    }

    /// Paced, one pointer move a refresh is one frame a refresh once the
    /// pacer has started, but for a refresh its confirming probe holds (the
    /// move goes out with the next frame). Each frame starts and is called
    /// at the pacer's call instant (its work is nothing on the manual
    /// clock, so the hold waits for nothing), and the pacer reads each
    /// frame on time;
    /// each present finds the frame before it done on the GPU (a present
    /// never finds its own), so the pacer learns a frame's G-time after its
    /// reading, as on a display whose frames' GPU work outlasts the call's
    /// lead.
    #[test]
    fn a_paced_pointer_move_a_refresh_is_a_paced_frame_a_refresh() {
        let mut headless = paced_loop();
        for x in 0..32_u16 {
            headless.next_refresh();
            headless.pointer_move(f32::from(x), 0.0);
            headless.run_refresh();
        }
        let probe_count = |headless: &HeadlessLoop| {
            headless
                .core()
                .last_note()
                .map_or(0, |(_, note)| note.counts.probes)
        };
        let (frames, probes_before) = (headless.core().presented_calls(), probe_count(&headless));
        for x in 0..64_u16 {
            headless.next_refresh();
            headless.pointer_move(f32::from(x), 0.0);
            let presented = headless.run_refresh();
            let (_, note) = headless.core().last_note().expect("the pacer read a frame");
            let reading = note
                .reading
                .expect("a reading of the newest presented frame");
            assert_eq!(
                (reading.late, reading.landing),
                (0, Landing::Clean),
                "move {x} on time: {note:?}"
            );
            assert!(presented <= 1, "move {x}");
            if presented == 1 {
                let pace = headless.core().last_pace().expect("a paced frame");
                assert_eq!(
                    Some(headless.now()),
                    instant_from_stamp_ns(pace.call_ns),
                    "move {x}: the frame was called at the pacer's instant"
                );
                let (read, _) = headless.core().last_presented().expect("a frame read");
                let done = FrameGpuCost {
                    frame_id: read,
                    cost: GPU,
                    late_start: None,
                };
                assert_eq!(
                    headless.window_loop.presenter().gpu_done(),
                    [done],
                    "move {x}"
                );
            }
        }
        let probed = probe_count(&headless) - probes_before;
        assert!((1..=2).contains(&probed), "{probed} probes in 64 refreshes");
        assert_eq!(headless.core().presented_calls(), frames + 64 - probed);
        assert_eq!(headless.core().skipped(), 0);
    }

    /// Paced, a loop with nothing to draw presents nothing and arms
    /// nothing: the pacer times frames, and there is none.
    #[test]
    fn a_paced_idle_refresh_presents_nothing() {
        let mut headless = paced_loop();
        let frames = headless.core().presented_calls();
        for _ in 0..16 {
            headless.next_refresh();
            assert_eq!(headless.run_refresh(), 0);
        }
        assert_eq!(headless.core().presented_calls(), frames);
        assert_eq!(headless.armed(), None, "an idle paced loop arms nothing");
    }

    /// The surface holds a paced present call to its instant (the clock
    /// moves to it, never back), and each present finds the earlier frames
    /// whose GPU end has come by its call, oldest first, never its own.
    #[test]
    fn the_paced_surface_holds_the_call_and_finds_the_frames_done_by_it() {
        let mut headless = HeadlessLoop::paced(PERIOD, GPU);
        let mut surface = HeadlessSurface::new(
            Arc::clone(&headless.clock),
            headless.now(),
            PERIOD,
            Some(Box::new(GpuEnds::new(GPU))),
        );
        let start = headless.now();
        // Held half a refresh: its own GPU end (1 ms after its submit) has
        // come by its call, but a present never finds its own frame.
        let call = start + PERIOD / 2;
        let first = surface
            .present(Some(7), Some(call), |()| {})
            .expect("presented");
        assert_eq!((first.submitted, first.present_called), (start, call));
        assert_eq!(headless.now(), call, "held to the call");
        assert_eq!(
            (first.gpu_cost, first.gpu_newest),
            (GpuCostSample::Unmeasured, None)
        );
        assert!(
            surface.gpu_done().is_empty(),
            "frame 7 is left to a later present"
        );
        // Called at once: it finds frame 7, and its own GPU end is still to
        // come.
        let early = surface
            .present(Some(8), Some(start), |()| {})
            .expect("presented");
        assert_eq!(early.present_called, call, "a past call is made at once");
        let seven = FrameGpuCost {
            frame_id: 7,
            cost: GPU,
            late_start: None,
        };
        assert_eq!(
            (early.gpu_cost, early.gpu_newest),
            (GpuCostSample::Fresh(GPU), Some(seven))
        );
        assert_eq!(surface.gpu_done(), [seven]);
        let unpaced = surface.present(Some(9), None, |()| {}).expect("presented");
        assert_eq!(unpaced.present_called, call);
        assert!(
            surface.gpu_done().is_empty(),
            "frames 8 and 9 are on the GPU"
        );
        // Both end at once, by the instant: the present finds them oldest
        // first, but not itself.
        headless.clock.set(call + GPU);
        let later = surface.present(Some(10), None, |()| {}).expect("presented");
        let [eight, nine] = [8, 9].map(|frame_id| FrameGpuCost {
            frame_id,
            cost: GPU,
            late_start: None,
        });
        assert_eq!(later.gpu_newest, Some(nine));
        assert_eq!(surface.gpu_done(), [eight, nine]);
        let mut readings = Vec::new();
        headless.clock.set(start + PERIOD);
        surface.drain_presented(|reading| readings.push(reading.at));
        assert_eq!(
            readings,
            [Some(start + PERIOD); 4],
            "at the vsync after each call"
        );
        // A present held past the next vsync: the next refresh keeps the
        // clock, which never moves back.
        let held = headless.vsync + PERIOD + PERIOD / 4;
        headless.clock.set(held);
        headless.next_refresh();
        assert_eq!(headless.now(), held);
    }

    /// With a glass depth each drawable reaches the glass that many
    /// refreshes after the first vsync after its call, never before the
    /// refresh after the one before (a display's queue shows one a refresh,
    /// in order), and the readings come back oldest first, also after the
    /// ring wrapped: the pacer's grid ignores an older presented time.
    #[test]
    fn a_glass_depth_reads_each_drawable_that_many_refreshes_late_behind_the_one_before() {
        let clock = Arc::new(ManualClock::new(whole_second_after(Instant::now())));
        let start = clock.now();
        let mut surface = HeadlessSurface::new(Arc::clone(&clock), start, PERIOD, None);
        surface.glass_depth = Some(2);
        let present = |surface: &mut HeadlessSurface, refresh: u32| {
            clock.set(start + PERIOD * refresh + PERIOD / 2);
            surface.present(None, None, |()| {}).expect("presented");
        };
        let drain = |surface: &mut HeadlessSurface, refresh: u32| {
            clock.set(start + PERIOD * refresh);
            let mut glass = Vec::new();
            surface.drain_presented(|reading| {
                glass.push(
                    reading
                        .at
                        .map(|at| (at - start).as_nanos() / PERIOD.as_nanos()),
                );
            });
            glass
        };
        // Depth 2: called in refreshes 0 and 1, on the glass at 3 and 4.
        present(&mut surface, 0);
        present(&mut surface, 1);
        // Depth 1 from refresh 2: the queue holds it behind refresh 4.
        surface.glass_depth = Some(1);
        present(&mut surface, 2);
        assert_eq!(drain(&mut surface, 3), [Some(3)], "only the one due");
        // Two refreshes skipped: the queue drains, and depth 1 shows.
        present(&mut surface, 5);
        present(&mut surface, 6);
        assert_eq!(
            drain(&mut surface, 20),
            [Some(4), Some(5), Some(7), Some(8)],
            "oldest first"
        );
        // The ring wraps: twice its size, each drained as it comes due.
        for refresh in (20..).step_by(2).take(2 * READINGS) {
            present(&mut surface, refresh);
            let due = refresh + 2;
            assert_eq!(drain(&mut surface, due), [Some(u128::from(due))]);
        }
        // Without a depth, two calls in one refresh read one vsync.
        let mut flat = HeadlessSurface::new(Arc::clone(&clock), start, PERIOD, None);
        present(&mut flat, 60);
        present(&mut flat, 60);
        assert_eq!(drain(&mut flat, 61), [Some(61), Some(61)]);
    }

    /// The paced workloads' stub keeps no note of the pacer's readings, as
    /// the product's core keeps none.
    #[test]
    fn the_paced_workloads_stub_keeps_no_notes() {
        let mut headless = HeadlessLoop::paced(PERIOD, GPU);
        for x in 0..40_u16 {
            headless.next_refresh();
            headless.pointer_move(f32::from(x), 0.0);
            headless.run_refresh();
        }
        assert!(headless.core().presented_calls() > 30);
        assert!(headless.core().last_note().is_none());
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

    /// A paced loop over the stub, recording its frames in `timings`, at
    /// glass depth `depth`, warmed up: its first frame presented.
    #[cfg(feature = "metrics")]
    fn recorded_paced_loop(
        depth: u32,
        timings: &Arc<crate::metrics::window_timings::WindowTimings>,
    ) -> HeadlessLoop {
        let mut headless =
            HeadlessLoop::paced_display_with_core(PERIOD, RefreshKind::Adaptive, GPU, |_| {
                StubCore::new()
            })
            .with_glass_depth(depth)
            .with_timings(Arc::clone(timings));
        for _ in 0..8 {
            headless.next_refresh();
            headless.run_refresh();
        }
        headless
    }

    /// `n` refreshes, a pointer move each.
    #[cfg(feature = "metrics")]
    fn moves(headless: &mut HeadlessLoop, n: u16) {
        for x in 0..n {
            headless.next_refresh();
            headless.pointer_move(f32::from(x), 0.0);
            headless.run_refresh();
        }
    }

    /// Frame records with the drawable's presented time, oldest first.
    #[cfg(feature = "metrics")]
    fn timed_records(
        timings: &crate::metrics::window_timings::WindowTimings,
    ) -> Vec<kui_frame::timings::FrameTimings> {
        use kui_frame::timings::PresentedSource;

        let mut records = Vec::new();
        timings.ring().latest(1_024, &mut records);
        records.retain(|record| record.presented_source == PresentedSource::DrawablePresentedTime);
        records
    }

    /// The newest record's frame.
    #[cfg(feature = "metrics")]
    fn newest_frame(timings: &crate::metrics::window_timings::WindowTimings) -> u64 {
        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        records.last().map_or(0, |record| record.frame_id)
    }

    /// F-451: a paced frame's record carries the pacer's reading. The first
    /// frame, planned before the grid had an anchor, is unread; at the
    /// display's depth 2 the frames after it read late 2 at floor 2.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_paced_record_carries_the_pacers_reading_at_the_displays_depth() {
        use kui_frame::timings::PaceSample;

        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 1_024));
        let mut headless = recorded_paced_loop(2, &timings);
        moves(&mut headless, 200);
        let records = timed_records(&timings);
        assert!(records.len() > 150, "{} timed", records.len());
        assert_eq!(records[0].frame_id, 1);
        assert_eq!(records[0].pace, PaceSample::Unread, "planned off the grid");
        let read = PaceSample::Read { late: 2, floor: 2 };
        let steady = &records[records.len() - 100..];
        assert!(
            steady.iter().all(|record| record.pace == read),
            "{:?}",
            steady.iter().map(|record| record.pace).collect::<Vec<_>>()
        );
        // Unpaced, the records say so.
        let unpaced = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 64));
        let mut headless = HeadlessLoop::new(PERIOD).with_timings(Arc::clone(&unpaced));
        for _ in 0..8 {
            headless.next_refresh();
            headless.run_refresh();
        }
        moves(&mut headless, 16);
        // The first frame and the first 15 moves': the 16th's reading is due
        // at the next vsync.
        let records = timed_records(&unpaced);
        assert_eq!(records.len(), 16, "{records:?}");
        assert!(
            records
                .iter()
                .all(|record| record.pace == PaceSample::Unpaced)
        );
    }

    /// F-451: a frame that lands a refresh deeper than the pacer's floor
    /// reads late against it, until the pacer's skip drains the queue; a
    /// display that stays deeper reads late until the pacer's floor rises
    /// to it, then on time.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_frame_a_refresh_deeper_reads_late_against_the_pacers_floor() {
        use kui_frame::timings::PaceSample;

        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 1_024));
        let mut headless = recorded_paced_loop(2, &timings);
        moves(&mut headless, 200);
        let planted = newest_frame(&timings) + 1;
        headless.set_glass_depth(3);
        moves(&mut headless, 1);
        headless.set_glass_depth(2);
        moves(&mut headless, 60);
        let after: Vec<_> = timed_records(&timings)
            .into_iter()
            .filter(|record| record.frame_id >= planted)
            .map(|record| record.pace)
            .collect();
        let deep = PaceSample::Read { late: 3, floor: 2 };
        let at_floor = PaceSample::Read { late: 2, floor: 2 };
        let late = after.iter().filter(|pace| **pace == deep).count();
        assert!((1..=4).contains(&late), "{after:?}");
        assert!(
            after[after.len() - 30..]
                .iter()
                .all(|pace| *pace == at_floor),
            "{after:?}"
        );
        // Deeper for good: late against floor 2 until the floor rises.
        let deeper = newest_frame(&timings) + 1;
        headless.set_glass_depth(3);
        moves(&mut headless, 400);
        let after: Vec<_> = timed_records(&timings)
            .into_iter()
            .filter(|record| record.frame_id >= deeper)
            .map(|record| record.pace)
            .collect();
        assert!(
            after.contains(&deep),
            "late before the floor rose: {after:?}"
        );
        let risen = PaceSample::Read { late: 3, floor: 3 };
        assert!(
            after[after.len() - 30..].iter().all(|pace| *pace == risen),
            "{after:?}"
        );
    }

    /// F-451: a display change resets the pacer's grid (`follow`): the frames
    /// planned before the new grid has an anchor are unread, and the pacer
    /// reads the frames after them again. On a fixed-rate display, at depth
    /// 1 (the DELL's and the LG's floor).
    #[cfg(feature = "metrics")]
    #[test]
    fn a_display_change_reads_unread_until_the_new_grid_has_an_anchor() {
        use kui_frame::timings::PaceSample;

        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 1_024));
        let mut headless =
            HeadlessLoop::paced_display_with_core(PERIOD, RefreshKind::Fixed, GPU, |_| {
                StubCore::new()
            })
            .with_glass_depth(1)
            .with_timings(Arc::clone(&timings));
        moves(&mut headless, 100);
        let read = PaceSample::Read { late: 1, floor: 1 };
        let records = timed_records(&timings);
        assert_eq!(records[0].pace, PaceSample::Unread, "the first frame");
        assert!(
            records[records.len() - 30..]
                .iter()
                .all(|record| record.pace == read)
        );
        let moved = newest_frame(&timings) + 1;
        headless.send(WindowEvent::DisplayChanged {
            display: PaceDisplay {
                id: 2,
                period_ns: u64::try_from(PERIOD.as_nanos()).expect("a period"),
                kind: RefreshKind::Fixed,
            },
            max_drawable_px: None,
        });
        moves(&mut headless, 100);
        let after: Vec<_> = timed_records(&timings)
            .into_iter()
            .filter(|record| record.frame_id >= moved)
            .map(|record| record.pace)
            .collect();
        let unread = after
            .iter()
            .take_while(|pace| **pace == PaceSample::Unread)
            .count();
        assert!(unread >= 1, "planned off the new grid: {after:?}");
        assert!(
            after[unread..]
                .iter()
                .all(|pace| matches!(pace, PaceSample::Read { .. })),
            "{after:?}"
        );
        assert!(
            after[after.len() - 30..].iter().all(|pace| *pace == read),
            "{after:?}"
        );
    }

    /// F-620 (b): a rate change with a drawable in flight and a frame every
    /// refresh: a rise, 75 -> 120 Hz, at glass depth 1 (the DELL's and the
    /// LG's floor) and 2 (the panel's), and a drop, 120 -> 75 Hz, at depth
    /// 2. The drawable in flight keeps its old-grid reading; every later
    /// frame's reading lands on the new grid. While the previous glass
    /// stayed on the old grid, a rise clamped each later reading to it plus
    /// the new period: off the new grid (1.67 ms at depth 1).
    #[test]
    fn a_rate_change_with_a_frame_in_flight_reads_later_frames_on_the_new_grid() {
        const HZ_75: Duration = Duration::from_nanos(13_333_333);
        const HZ_120: Duration = Duration::from_nanos(8_333_333);
        fn moved(headless: &mut HeadlessLoop, x: u16) {
            headless.next_refresh();
            headless.pointer_move(f32::from(x), 0.0);
            headless.run_refresh();
        }
        let nanos = |span: Duration| u64::try_from(span.as_nanos()).expect("a span");
        for (name, from, to, kind, depth) in [
            (
                "75 -> 120 Hz, depth 1",
                HZ_75,
                HZ_120,
                RefreshKind::Fixed,
                1,
            ),
            (
                "75 -> 120 Hz, depth 2",
                HZ_75,
                HZ_120,
                RefreshKind::Adaptive,
                2,
            ),
            (
                "120 -> 75 Hz, depth 2",
                HZ_120,
                HZ_75,
                RefreshKind::Adaptive,
                2,
            ),
        ] {
            let mut headless =
                HeadlessLoop::paced_display_with_core(from, kind, GPU, |_| StubCore::new())
                    .with_glass_depth(depth);
            for x in 0..60 {
                moved(&mut headless, x);
            }
            let in_flight = headless
                .window_loop
                .presenter_mut()
                .last_glass
                .expect("a drawable read");
            let origin = headless.change_period(to);
            // The case the fix is for: the drawable in flight lands after
            // the change, off the new grid.
            assert!(in_flight > origin, "{name}: a drawable in flight");
            assert_ne!(
                nanos(in_flight - origin) % nanos(to),
                0,
                "{name}: on the old grid"
            );
            let mut later: Vec<(u64, Instant)> = Vec::new();
            for x in 0..120 {
                moved(&mut headless, x);
                if let Some((frame, Some(at))) = headless.core().last_presented()
                    && at > in_flight
                    && later.last().is_none_or(|&(last, _)| last != frame)
                {
                    later.push((frame, at));
                }
            }
            assert!(later.len() >= 60, "{name}: {} later readings", later.len());
            let off: Vec<_> = later
                .iter()
                .map(|&(frame, at)| (frame, nanos(at - origin) % nanos(to)))
                .filter(|&(_, phase)| phase != 0)
                .collect();
            assert!(
                off.is_empty(),
                "{name}: frames read off the new grid (frame, ns past a vsync): {off:?}"
            );
        }
    }

    /// The headless driver carries the screen's opening maximum drawable size
    /// and updates it on `WindowEvent::DisplayChanged`, including when only the
    /// screen size changes at the same refresh rate.
    #[test]
    fn headless_loop_carries_max_drawable_px_at_open_and_on_display_changed() {
        let mut headless = HeadlessLoop::new(PERIOD).with_max_drawable_px(Some((3024, 1964)));
        assert_eq!(headless.max_drawable_px(), Some((3024, 1964)));
        let display = PaceDisplay {
            id: 1,
            period_ns: 8_333_333,
            kind: RefreshKind::Adaptive,
        };
        headless.next_refresh();
        headless.send(WindowEvent::DisplayChanged {
            display,
            max_drawable_px: Some((5120, 2880)),
        });
        headless.run_refresh();
        assert_eq!(headless.max_drawable_px(), Some((5120, 2880)));
    }

    // Held wakes (F-497): what the loop holds, and where it wakes it. Each
    // test runs on its own thread, so this thread's counts are its own;
    // `wake_defer::enable` is process-wide and sticky, which only opens the
    // loop's scopes in the other tests here (none of them wakes a task).

    /// A waker that counts its wakes.
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn counter() -> (Arc<Count>, Waker) {
        let count = Arc::new(Count(AtomicUsize::new(0)));
        (Arc::clone(&count), Waker::from(count))
    }

    /// Where [`WakingCore`] sends: each a wake of its one waker through the
    /// thread's deferral, as a send to a parked task makes.
    #[derive(Clone, Copy, Debug, Default)]
    struct Sends {
        event: bool,
        build: bool,
        next_wake: bool,
        /// The covered window's ingest.
        ingest: bool,
        /// The core's `presented_call`: after the present call's flush.
        presented_call: bool,
        /// The build unwinds after its send.
        unwind: bool,
    }

    /// Where a paced frame's encode moves the clock to, from the instant its
    /// present call is planned for: a frame that used up its lead.
    type MoveTo = fn(Instant) -> Instant;

    /// A stub whose app code sends where [`Sends`] says. `seen` holds each
    /// send, each present call and each skipped frame: where, the wakes
    /// held on the thread after it, and the wakes made by then. `encoded`
    /// holds the same two at each encode (inside the frame's work, before
    /// its hold and its present call: F-497 wakes nothing there). `presents`
    /// holds what each build returned: whether its frame presents.
    struct WakingCore {
        inner: StubCore,
        count: Arc<Count>,
        waker: Waker,
        sends: Sends,
        seen: Vec<(&'static str, usize, usize)>,
        encoded: Vec<(usize, usize)>,
        presents: Vec<bool>,
        /// The present call the frame being built is planned for (paced).
        call_at: Option<Instant>,
        /// Set: each paced frame's encode moves the clock this way.
        encode_to: Option<(Arc<ManualClock>, MoveTo)>,
        /// When the last present call was made.
        called: Option<Instant>,
    }

    impl WakingCore {
        fn new() -> Self {
            let (count, waker) = counter();
            Self {
                inner: StubCore::new(),
                count,
                waker,
                sends: Sends::default(),
                seen: Vec::new(),
                encoded: Vec::new(),
                presents: Vec::new(),
                call_at: None,
                encode_to: None,
                called: None,
            }
        }

        fn woken(&self) -> usize {
            self.count.0.load(Ordering::Relaxed)
        }

        fn note(&mut self, at: &'static str) {
            let held = wake_defer::counts().held;
            self.seen.push((at, held, self.woken()));
        }

        fn send(&mut self, at: &'static str) {
            wake_defer::wake(self.waker.clone());
            self.note(at);
        }
    }

    impl UiCore<()> for WakingCore {
        fn event(&mut self, event: &WindowEvent, now: Instant) -> bool {
            if self.sends.event {
                self.send("event");
            }
            UiCore::<()>::event(&mut self.inner, event, now)
        }

        fn next_wake(&mut self, now: Instant) -> ControlFlow {
            if self.sends.next_wake {
                self.send("next_wake");
            }
            UiCore::<()>::next_wake(&mut self.inner, now)
        }

        fn build(&mut self, frame: &FrameContext) -> BuildOutcome {
            self.call_at = frame
                .pace
                .and_then(|pace| instant_from_stamp_ns(pace.call_ns));
            if self.sends.build {
                self.send("build");
            }
            assert!(!self.sends.unwind, "a build that unwinds");
            let built = UiCore::<()>::build(&mut self.inner, frame);
            self.presents.push(built.present);
            built
        }

        fn ingest(&mut self, now: Instant) {
            if self.sends.ingest {
                self.send("ingest");
            }
            UiCore::<()>::ingest(&mut self.inner, now);
        }

        fn encode(&mut self, target: &mut ()) {
            let held = wake_defer::counts().held;
            self.encoded.push((held, self.woken()));
            if let (Some((clock, to)), Some(call)) = (&self.encode_to, self.call_at) {
                clock.set(to(call).max(clock.now()));
            }
            UiCore::<()>::encode(&mut self.inner, target);
        }

        fn replanned(&mut self, frame_id: u64, pace: PaceStart) {
            self.call_at = instant_from_stamp_ns(pace.call_ns);
            UiCore::<()>::replanned(&mut self.inner, frame_id, pace);
        }

        fn presented_call(&mut self, record: &FrameTimings) {
            self.called = record
                .stamp(FrameStage::PresentCalled)
                .and_then(instant_from_stamp_ns);
            if self.sends.presented_call {
                wake_defer::wake(self.waker.clone());
            }
            self.note("presented_call");
            UiCore::<()>::presented_call(&mut self.inner, record);
        }

        fn skipped(&mut self, frame_id: u64, outcome: SlotOutcome) {
            self.note("skipped");
            UiCore::<()>::skipped(&mut self.inner, frame_id, outcome);
        }
    }

    /// An unpaced loop on a [`WakingCore`], with deferral on, its first
    /// frame presented and its link stopped; the core then sends where
    /// `sends` says.
    fn waking_loop(sends: Sends) -> HeadlessLoop<WakingCore> {
        waking_loop_on(false, sends)
    }

    /// [`waking_loop`], paced (`paced`, on an adaptive-rate display, as
    /// [`HeadlessLoop::paced`]) or on the scheduler's slots.
    fn waking_loop_on(paced: bool, sends: Sends) -> HeadlessLoop<WakingCore> {
        wake_defer::enable();
        let mut headless = if paced {
            HeadlessLoop::paced_with_core(PERIOD, GPU, |_| WakingCore::new())
        } else {
            HeadlessLoop::with_core(PERIOD, |_| WakingCore::new())
        };
        for _ in 0..8 {
            headless.next_refresh();
            headless.refresh();
        }
        assert_eq!(
            headless.core().inner.presented_calls(),
            1,
            "the first frame"
        );
        let core = headless.core_mut();
        core.sends = sends;
        core.seen.clear();
        core.encoded.clear();
        core.presents.clear();
        headless
    }

    /// [`HeadlessLoop::refresh`], one iteration at a time: `each` sees the
    /// loop as each iteration returns, with what it returned.
    fn refresh_by_iteration<U: UiCore<()>>(
        headless: &mut HeadlessLoop<U>,
        mut each: impl FnMut(&HeadlessLoop<U>, Iteration),
    ) {
        let (vsync, period) = (headless.vsync, headless.period);
        headless.window_loop.wake().tick(LinkTick {
            timestamp: vsync,
            target: vsync + period,
            period,
            native_period: period,
        });
        let next = vsync + period;
        let mut deadlines = 0;
        loop {
            let mut iterations = 0;
            loop {
                iterations += 1;
                assert!(iterations <= MAX_ITERATIONS, "the loop did not park");
                let iteration = headless.window_loop.iterate();
                each(headless, iteration);
                match iteration {
                    Iteration::Park => break,
                    Iteration::Again => {}
                    Iteration::End => panic!("the window loop ended"),
                }
            }
            let Some(at) = headless.take_armed_before(next) else {
                return;
            };
            deadlines += 1;
            assert!(deadlines <= MAX_DEADLINES, "deadlines without end");
            headless.clock.set(at.max(headless.clock.now()));
            headless.window_loop.wake().deadline(at);
        }
    }

    /// [`refresh_by_iteration`] on a [`WakingCore`]: what the thread read as
    /// the iteration in which the core first sent or noted returned. The
    /// wakes made by then, the wakes still held, and the drains in a hold
    /// since `before`.
    fn refresh_to_first_note(
        headless: &mut HeadlessLoop<WakingCore>,
        before: &wake_defer::Counts,
    ) -> Option<(usize, usize, u64)> {
        let mut at_return = None;
        refresh_by_iteration(headless, |headless, _| {
            if at_return.is_none() && !headless.core().seen.is_empty() {
                let counts = wake_defer::counts();
                at_return = Some((
                    headless.core().woken(),
                    counts.held,
                    counts.flushed_in_hold - before.flushed_in_hold,
                ));
            }
        });
        at_return
    }

    /// This thread's deferral counts and (`metrics`) where its held wakes
    /// went out, read before a step (F-584).
    struct Readings {
        counts: wake_defer::Counts,
        #[cfg(feature = "metrics")]
        exits: wake_defer::Exits,
    }

    impl Readings {
        fn now() -> Self {
            Self {
                counts: wake_defer::counts(),
                #[cfg(feature = "metrics")]
                exits: wake_defer::exits(),
            }
        }

        /// Since this reading: `n` wakes were held and are made, none is
        /// held now, none overflowed, none was made at once on the UI
        /// thread, and (`metrics`) all `n` went out at `exit`, so the exits
        /// add up to the wakes held.
        #[track_caller]
        fn assert_made_at(&self, exit: wake_defer::Exit, n: u64, label: &str) {
            let after = wake_defer::counts();
            let deferred = after.deferred - self.counts.deferred;
            assert_eq!(deferred, n, "{label}: wakes held");
            assert_eq!(after.held, 0, "{label}: none left held");
            assert_eq!(
                (after.overflowed, after.direct_on_ui),
                (self.counts.overflowed, self.counts.direct_on_ui),
                "{label}: none overflowed or made at once on the UI thread"
            );
            #[cfg(feature = "metrics")]
            {
                let exits = wake_defer::exits().since(&self.exits);
                assert_eq!(exits.get(exit), n, "{label}: made at {exit:?}: {exits:?}");
                assert_eq!(
                    exits.total(),
                    deferred,
                    "{label}: the exits add up to the wakes held: {exits:?}"
                );
            }
            #[cfg(not(feature = "metrics"))]
            let _ = exit;
        }
    }

    /// k-design Amendment G.6's product guard: a build that sends to a
    /// parked task and then has nothing to present (a clean frame, as the
    /// window probe's go 0 built) makes no present call, so neither the
    /// hold nor the call's return wakes what it held. The iteration's
    /// scope does, when it ends: the wake is made by the time the iteration
    /// that built returns, with nothing left held and none flushed in a
    /// hold, on the scheduler's slots and paced alike.
    #[test]
    fn a_clean_builds_held_wake_is_made_by_the_time_its_iteration_returns() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(
                paced,
                Sends {
                    build: true,
                    ..Sends::default()
                },
            );
            headless.core_mut().inner.set_clean(true);
            let readings = Readings::now();
            let before = wake_defer::counts();
            let calls = headless.core().inner.presented_calls();
            headless.next_refresh();
            headless.pointer_move(1.0, 0.0);
            // At the return of the iteration that built: (wakes made, wakes
            // held on the thread, wakes flushed in a hold).
            let mut at_return = None;
            refresh_by_iteration(&mut headless, |headless, _| {
                if at_return.is_none() && !headless.core().presents.is_empty() {
                    let counts = wake_defer::counts();
                    at_return = Some((
                        headless.core().woken(),
                        counts.held,
                        counts.flushed_in_hold - before.flushed_in_hold,
                    ));
                }
            });
            let core = headless.core();
            assert_eq!(core.presents, [false], "paced {paced}: one clean build");
            assert_eq!(
                core.seen,
                [("build", 1, 0)],
                "paced {paced}: held in the build, and no present call"
            );
            assert_eq!(core.inner.presented_calls(), calls, "paced {paced}");
            assert_eq!(
                at_return,
                Some((1, 0, 0)),
                "paced {paced}: made by the iteration's return, none held, none in a hold"
            );
            let after = wake_defer::counts();
            assert_eq!(after.deferred - before.deferred, 1, "paced {paced}");
            assert_eq!(
                (after.held, after.overflowed, after.flushed_in_hold),
                (0, before.overflowed, before.flushed_in_hold),
                "paced {paced}"
            );
            assert_eq!(core.woken(), 1, "paced {paced}: made once");
            readings.assert_made_at(wake_defer::Exit::Clean, 1, &format!("paced {paced}"));
        }
    }

    // F-584: every way out of an iteration that holds a wake, one test
    // each, on the scheduler's slots and paced. Each asserts the wake is
    // made by the time the iteration that held it returns, and (`metrics`)
    // that it was counted at that way out, so the exits add up to the wakes
    // held. Each enters `FramePath::Ui`, so a wake made at once would be
    // counted (`direct_on_ui`) and fail it.

    /// A frame no event started (a demand on the wake slot, as a cell or a
    /// feed makes) runs its build in the scope its own step opens: on the
    /// slots `slot_step`'s Produce, paced `paced_step`'s Start. A clean
    /// build's held wake is then made as that iteration returns.
    #[test]
    fn a_build_no_event_started_holds_its_wake_in_its_steps_own_scope() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(
                paced,
                Sends {
                    build: true,
                    ..Sends::default()
                },
            );
            headless.core_mut().inner.set_clean(true);
            let before = Readings::now();
            headless.next_refresh();
            headless.wake().signal(WakeReason::PAINT);
            let at_return = refresh_to_first_note(&mut headless, &before.counts);
            let core = headless.core();
            assert_eq!(core.presents, [false], "paced {paced}: one clean build");
            assert_eq!(
                core.seen,
                [("build", 1, 0)],
                "paced {paced}: held in the build, with no event's scope open"
            );
            assert_eq!(at_return, Some((1, 0, 0)), "paced {paced}");
            before.assert_made_at(wake_defer::Exit::Clean, 1, &format!("paced {paced}"));
        }
    }

    /// A frame whose drawable acquire fails presents nothing: the build's
    /// held wake is made as the iteration returns, after the core heard of
    /// the skip.
    #[test]
    fn a_failed_acquires_held_wake_is_made_by_the_time_its_iteration_returns() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(
                paced,
                Sends {
                    build: true,
                    ..Sends::default()
                },
            );
            // Not transient: the loop owes no re-produce, so one frame.
            headless.window_loop.presenter_mut().fail.acquire = Some(SlotOutcome::NotVsynced);
            let presents = headless.presents();
            let before = Readings::now();
            headless.next_refresh();
            headless.pointer_move(1.0, 0.0);
            let at_return = refresh_to_first_note(&mut headless, &before.counts);
            let core = headless.core();
            assert_eq!(core.presents, [true], "paced {paced}: one build");
            assert_eq!(
                core.seen,
                [("build", 1, 0), ("skipped", 1, 0)],
                "paced {paced}: held through the skip"
            );
            assert_eq!(headless.presents(), presents, "paced {paced}: no present");
            assert_eq!(at_return, Some((1, 0, 0)), "paced {paced}");
            before.assert_made_at(
                wake_defer::Exit::AcquireFailed,
                1,
                &format!("paced {paced}"),
            );
        }
    }

    /// A frame whose present call fails (before its encode and its hold)
    /// neither holds nor flushes after a call: the build's held wake is made
    /// as the iteration returns.
    #[test]
    fn a_failed_present_calls_held_wake_is_made_by_the_time_its_iteration_returns() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(
                paced,
                Sends {
                    build: true,
                    ..Sends::default()
                },
            );
            headless.window_loop.presenter_mut().fail.present = Some(SlotOutcome::NotVsynced);
            let (presents, encoded) = (headless.presents(), headless.core().inner.encoded());
            let before = Readings::now();
            headless.next_refresh();
            headless.pointer_move(1.0, 0.0);
            let at_return = refresh_to_first_note(&mut headless, &before.counts);
            let core = headless.core();
            assert_eq!(core.presents, [true], "paced {paced}: one build");
            assert_eq!(
                core.seen,
                [("build", 1, 0), ("skipped", 1, 0)],
                "paced {paced}: held through the failed call"
            );
            assert_eq!(
                (headless.presents(), core.inner.encoded()),
                (presents, encoded),
                "paced {paced}: nothing encoded or presented"
            );
            assert_eq!(at_return, Some((1, 0, 0)), "paced {paced}");
            before.assert_made_at(
                wake_defer::Exit::PresentFailed,
                1,
                &format!("paced {paced}"),
            );
        }
    }

    /// A covered window builds nothing: an inbox that fills wakes it to
    /// ingest at once (no event), in the scope the slot step's Ingest opens.
    /// The ingest's held wake is made as that iteration returns.
    #[test]
    fn a_covered_ingests_held_wake_is_made_by_the_time_its_iteration_returns() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(paced, Sends::default());
            headless.next_refresh();
            headless.send(WindowEvent::Occluded { occluded: true });
            headless.refresh();
            assert!(headless.activity().occluded, "paced {paced}: covered");
            let core = headless.core_mut();
            core.sends = Sends {
                ingest: true,
                ..Sends::default()
            };
            let (built, ingests) = (core.inner.built(), core.inner.ingests());
            let before = Readings::now();
            headless.next_refresh();
            headless.wake().signal(WakeReason::FILLING);
            let at_return = refresh_to_first_note(&mut headless, &before.counts);
            let core = headless.core();
            assert_eq!(
                (core.inner.built(), core.inner.ingests()),
                (built, ingests + 1),
                "paced {paced}: one ingest and no build"
            );
            assert_eq!(core.seen, [("ingest", 1, 0)], "paced {paced}: held");
            assert_eq!(at_return, Some((1, 0, 0)), "paced {paced}");
            before.assert_made_at(wake_defer::Exit::Ingest, 1, &format!("paced {paced}"));
        }
    }

    /// An event that asks for no frame (the window entering its own
    /// presentation again) runs its handler in the event drain's scope; the
    /// iteration builds nothing and parks, and the handler's held wake is
    /// made as it returns, before the park.
    #[test]
    fn an_event_iteration_with_no_frame_makes_its_held_wake_before_it_parks() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(
                paced,
                Sends {
                    event: true,
                    ..Sends::default()
                },
            );
            let built = headless.core().inner.built();
            let before = Readings::now();
            headless.next_refresh();
            headless.send(WindowEvent::PresentationChanged {
                presentation: crate::window::WindowPresentation::Windowed,
            });
            let mut at_return = None;
            refresh_by_iteration(&mut headless, |headless, iteration| {
                if at_return.is_none() && !headless.core().seen.is_empty() {
                    let counts = wake_defer::counts();
                    at_return = Some((iteration, headless.core().woken(), counts.held));
                }
            });
            let core = headless.core();
            assert_eq!(core.inner.built(), built, "paced {paced}: no build");
            assert_eq!(core.seen, [("event", 1, 0)], "paced {paced}: held");
            assert_eq!(
                at_return,
                Some((Iteration::Park, 1, 0)),
                "paced {paced}: made as the iteration returns to park"
            );
            before.assert_made_at(wake_defer::Exit::NoFrame, 1, &format!("paced {paced}"));
        }
    }

    /// A wake made after the present call's flush (in the core's
    /// `presented_call`, as kui-app's rehover and probe hooks run) is held
    /// to the iteration's end, and made as it returns.
    #[test]
    fn a_wake_after_the_present_calls_flush_is_made_by_the_time_its_iteration_returns() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(
                paced,
                Sends {
                    presented_call: true,
                    ..Sends::default()
                },
            );
            let before = Readings::now();
            headless.next_refresh();
            headless.pointer_move(1.0, 0.0);
            let at_return = refresh_to_first_note(&mut headless, &before.counts);
            assert_eq!(
                headless.core().seen,
                [("presented_call", 1, 0)],
                "paced {paced}: held after the call"
            );
            assert_eq!(at_return, Some((1, 0, 0)), "paced {paced}");
            before.assert_made_at(wake_defer::Exit::Presented, 1, &format!("paced {paced}"));
        }
    }

    /// A paced frame whose present call is held with room for it (the pacer
    /// plans on its 2 ms seed until frames are measured, and the stub's
    /// build takes no time) wakes the build's held wake inside the hold,
    /// before the call.
    #[test]
    fn a_paced_frames_held_wake_is_made_in_its_present_calls_hold() {
        let _ui = kui_types::FramePath::Ui.enter();
        let mut headless = waking_loop_on(
            true,
            Sends {
                build: true,
                ..Sends::default()
            },
        );
        let before = Readings::now();
        headless.next_refresh();
        headless.pointer_move(1.0, 0.0);
        let at_return = refresh_to_first_note(&mut headless, &before.counts);
        assert_eq!(
            headless.core().seen,
            [("build", 1, 0), ("presented_call", 0, 1)],
            "held in the build, made before the call"
        );
        assert_eq!(
            headless.core().encoded,
            [(1, 0)],
            "still held at the encode, before the hold"
        );
        assert_eq!(at_return, Some((1, 0, 1)), "made in the hold");
        before.assert_made_at(wake_defer::Exit::Hold, 1, "paced");
    }

    /// A paced frame whose hold has no room for its held wake (its encode
    /// used up the lead: less than the spin and the room is left), or that
    /// has no hold (the call's instant has passed), still holds it at the
    /// call and has woken it by the core's `presented_call`, as an unpaced
    /// frame does: it is not kept to the scope's end, nor woken between its
    /// encode and its call (F-584, Fable B1). It pins the drain after the
    /// call and by `presented_call` (with `metrics`, counted as the call's
    /// flush), not its place among the loop's own steps between the two.
    #[test]
    fn a_paced_frame_with_no_room_in_its_hold_makes_its_held_wake_when_its_present_call_returns() {
        let _ui = kui_types::FramePath::Ui.enter();
        // Each: where the encode leaves the clock, and whether the hold
        // then holds the call to its instant.
        let cases: [(&str, MoveTo, bool); 2] = [
            ("no room", |call| call - Duration::from_micros(300), true),
            ("no hold", |call| call + Duration::from_micros(100), false),
        ];
        for (case, to, held_to_call) in cases {
            let mut headless = waking_loop_on(
                true,
                Sends {
                    build: true,
                    ..Sends::default()
                },
            );
            let clock = Arc::clone(&headless.clock);
            headless.core_mut().encode_to = Some((clock, to));
            let before = Readings::now();
            headless.next_refresh();
            headless.pointer_move(1.0, 0.0);
            let at_return = refresh_to_first_note(&mut headless, &before.counts);
            let held_at_call = headless.window_loop.presenter_mut().held_at_call.take();
            let core = headless.core();
            let call = core.call_at.expect("a paced frame");
            assert_eq!(
                core.called,
                Some(if held_to_call { call } else { to(call) }),
                "{case}: the present call's instant"
            );
            assert_eq!(core.encoded, [(1, 0)], "{case}: still held at the encode");
            assert_eq!(
                held_at_call,
                Some(1),
                "{case}: still held at the call, after the encode and the hold"
            );
            assert_eq!(
                core.seen,
                [("build", 1, 0), ("presented_call", 0, 1)],
                "{case}: made after the call, by `presented_call`"
            );
            assert_eq!(at_return, Some((1, 0, 0)), "{case}: none in a hold");
            before.assert_made_at(wake_defer::Exit::Call, 1, case);
        }
    }

    /// The exits add up at every iteration's return, over one loop that
    /// takes every way out in turn (`metrics`: the wakes held so far equal
    /// those counted at an exit plus those still held), and every wake held
    /// is made once.
    #[test]
    fn every_held_wake_is_counted_at_one_exit_at_every_iterations_return() {
        let _ui = kui_types::FramePath::Ui.enter();
        for paced in [false, true] {
            let mut headless = waking_loop_on(paced, Sends::default());
            let before = Readings::now();
            let mut iterations = 0;
            // This refresh and two more with `sends`: a paced frame may
            // start a refresh after its input.
            let mut check = |headless: &mut HeadlessLoop<WakingCore>, sends: Sends| {
                headless.core_mut().sends = sends;
                for refresh in 0..3 {
                    if refresh > 0 {
                        headless.next_refresh();
                    }
                    refresh_by_iteration(headless, |_, _| {
                        iterations += 1;
                        let counts = wake_defer::counts();
                        assert_eq!(counts.held, 0, "paced {paced}: held past a return");
                        #[cfg(feature = "metrics")]
                        assert_eq!(
                            wake_defer::exits().since(&before.exits).total(),
                            counts.deferred - before.counts.deferred,
                            "paced {paced}: the exits add up"
                        );
                    });
                }
            };
            let build = Sends {
                build: true,
                ..Sends::default()
            };
            let event = Sends {
                event: true,
                ..Sends::default()
            };
            for step in 0_u8..7 {
                headless.next_refresh();
                match step {
                    0 => headless.core_mut().inner.set_clean(true),
                    1 => {
                        headless.core_mut().inner.set_clean(false);
                        headless.window_loop.presenter_mut().fail.acquire =
                            Some(SlotOutcome::NotVsynced);
                    }
                    2 => {
                        headless.window_loop.presenter_mut().fail.present =
                            Some(SlotOutcome::NotVsynced);
                    }
                    _ => {}
                }
                let sends = match step {
                    3 => Sends {
                        presented_call: true,
                        ..event
                    },
                    5 => event,
                    6 => Sends {
                        ingest: true,
                        ..Sends::default()
                    },
                    _ => build,
                };
                match step {
                    5 => headless.send(WindowEvent::PresentationChanged {
                        presentation: crate::window::WindowPresentation::Windowed,
                    }),
                    6 => {
                        headless.send(WindowEvent::Occluded { occluded: true });
                        check(&mut headless, Sends::default());
                        headless.next_refresh();
                        headless.wake().signal(WakeReason::FILLING);
                    }
                    _ => headless.pointer_move(f32::from(step), 0.0),
                }
                check(&mut headless, sends);
            }
            let after = wake_defer::counts();
            let held = after.deferred - before.counts.deferred;
            assert_eq!(held, 8, "paced {paced}: each send held");
            assert_eq!(
                u64::try_from(headless.core().woken()).ok(),
                Some(held),
                "paced {paced}: each made once"
            );
            assert!(iterations > 7, "paced {paced}: {iterations} iterations");
            assert_eq!(
                (after.held, after.direct_on_ui),
                (0, before.counts.direct_on_ui),
                "paced {paced}"
            );
            #[cfg(feature = "metrics")]
            {
                use wake_defer::Exit;
                let exits = wake_defer::exits().since(&before.exits);
                for exit in [
                    Exit::Clean,
                    Exit::AcquireFailed,
                    Exit::PresentFailed,
                    Exit::Presented,
                    Exit::Ingest,
                ] {
                    assert_eq!(exits.get(exit), 1, "paced {paced}: {exit:?}: {exits:?}");
                }
                // Step 3's event send: on the slots its frame is built in
                // the event's own iteration, so that frame's hold or call
                // makes it; paced, the event's iteration parks first.
                let (no_frame, in_frame) = if paced { (2, 1) } else { (1, 2) };
                assert_eq!(
                    (
                        exits.get(Exit::NoFrame),
                        exits.get(Exit::Hold) + exits.get(Exit::Call),
                        exits.get(Exit::Unwind),
                    ),
                    (no_frame, in_frame, 0),
                    "paced {paced}: {exits:?}"
                );
                assert_eq!(exits.total(), held, "paced {paced}: {exits:?}");
            }
        }
    }

    /// An idle tick runs no app code, so it opens no scope (and touches no
    /// thread-local); an iteration that takes input opens one.
    #[test]
    fn an_idle_tick_opens_no_scope() {
        let mut headless = waking_loop(Sends::default());
        let before = wake_defer::counts().scopes;
        for _ in 0..16 {
            headless.next_refresh();
            headless.refresh();
        }
        assert_eq!(headless.core().inner.built(), 1, "nothing was built");
        assert_eq!(wake_defer::counts().scopes, before, "16 idle ticks");
        headless.next_refresh();
        headless.pointer_move(1.0, 0.0);
        headless.refresh();
        assert_eq!(headless.core().inner.built(), 2);
        assert!(wake_defer::counts().scopes > before, "a frame opens one");
    }

    /// A build's send is held through the frame and woken after its present
    /// call, by the core's `presented_call` (an unpaced frame has no
    /// hold); an event handler's send is held through the same iteration's
    /// frame, and woken by the same flush. Each is still held at the frame's
    /// encode and at its present call, after the encode: none goes out
    /// inside the frame's work, before the call (F-497). Two
    /// held in one iteration go out in one drain, and (`metrics`) each is
    /// counted: the counts are wakers, not drains (F-584).
    #[test]
    fn a_frames_held_wake_goes_out_when_its_present_call_returns() {
        let _ui = kui_types::FramePath::Ui.enter();
        let mut headless = waking_loop(Sends {
            build: true,
            ..Sends::default()
        });
        let readings = Readings::now();
        let before = wake_defer::counts();
        headless.next_refresh();
        headless.pointer_move(1.0, 0.0);
        headless.refresh();
        assert_eq!(
            headless.core().seen,
            [("build", 1, 0), ("presented_call", 0, 1)],
            "held in the build, woken by the present call's return"
        );
        assert_eq!(
            headless.core().encoded,
            [(1, 0)],
            "still held at the encode, before the call"
        );
        assert_eq!(
            headless.window_loop.presenter_mut().held_at_call.take(),
            Some(1),
            "still held at the call, after the encode"
        );
        let after = wake_defer::counts();
        assert_eq!(after.deferred - before.deferred, 1);
        assert_eq!(after.flushed_in_hold, before.flushed_in_hold, "no hold");
        assert_eq!((after.held, after.overflowed), (0, 0));

        let core = headless.core_mut();
        core.sends = Sends {
            event: true,
            ..Sends::default()
        };
        core.seen.clear();
        core.encoded.clear();
        headless.next_refresh();
        headless.pointer_move(2.0, 0.0);
        headless.refresh();
        assert_eq!(
            headless.core().seen,
            [("event", 1, 1), ("presented_call", 0, 2)],
            "held in the handler, woken by the frame's present call's return"
        );
        assert_eq!(
            headless.core().encoded,
            [(1, 1)],
            "the handler's still held at the encode"
        );
        assert_eq!(
            headless.window_loop.presenter_mut().held_at_call.take(),
            Some(1),
            "the handler's still held at the call"
        );
        assert_eq!(wake_defer::counts().held, 0);

        // Two held in one iteration, made by one drain: each counts.
        let core = headless.core_mut();
        core.sends = Sends {
            event: true,
            build: true,
            ..Sends::default()
        };
        core.seen.clear();
        core.encoded.clear();
        headless.next_refresh();
        headless.pointer_move(3.0, 0.0);
        headless.refresh();
        assert_eq!(
            headless.core().seen,
            [("event", 1, 2), ("build", 2, 2), ("presented_call", 0, 4)],
            "both held, both woken by the present call's return"
        );
        assert_eq!(
            headless.core().encoded,
            [(2, 2)],
            "both still held at the encode"
        );
        assert_eq!(
            headless.window_loop.presenter_mut().held_at_call.take(),
            Some(2),
            "both still held at the call"
        );
        readings.assert_made_at(wake_defer::Exit::Call, 4, "three frames, four wakes");
    }

    /// The paced surface's hold wakes what the thread holds when it has
    /// room for it ([`flush_room`]), before its clock moves to the call,
    /// and leaves it held when it has not.
    #[test]
    fn the_paced_surfaces_hold_wakes_what_is_held_when_it_has_room() {
        wake_defer::enable();
        let headless = HeadlessLoop::paced(PERIOD, GPU);
        let mut surface = HeadlessSurface::new(
            Arc::clone(&headless.clock),
            headless.now(),
            PERIOD,
            Some(Box::new(GpuEnds::new(GPU))),
        );
        let (count, waker) = counter();
        let readings = Readings::now();
        let open = wake_defer::scope();
        wake_defer::wake(waker);
        let before = wake_defer::counts();
        // 0.5 ms: under the spin and the room.
        let near = headless.now() + Duration::from_micros(500);
        surface
            .present(Some(1), Some(near), |()| {})
            .expect("presented");
        assert_eq!(count.0.load(Ordering::Relaxed), 0, "no room: still held");
        assert_eq!(wake_defer::counts().held, 1);
        // Half a refresh: room.
        let call = headless.now() + PERIOD / 2;
        let held = surface
            .present(Some(2), Some(call), |()| {})
            .expect("presented");
        assert_eq!(held.present_called, call);
        assert_eq!(count.0.load(Ordering::Relaxed), 1, "woken in the hold");
        let after = wake_defer::counts();
        assert_eq!(after.held, 0);
        assert_eq!(after.flushed_in_hold, before.flushed_in_hold + 1);
        drop(open);
        assert_eq!(count.0.load(Ordering::Relaxed), 1, "and only once");
        readings.assert_made_at(wake_defer::Exit::Hold, 1, "the surface's hold");
    }

    /// An iteration that unwinds still wakes what it held (the scope's drop
    /// runs on the unwind) and leaves no scope open on the thread.
    #[test]
    fn an_iteration_that_unwinds_wakes_what_it_held_and_leaves_no_scope_open() {
        let _ui = kui_types::FramePath::Ui.enter();
        let mut headless = waking_loop(Sends {
            build: true,
            unwind: true,
            ..Sends::default()
        });
        let readings = Readings::now();
        headless.next_refresh();
        headless.pointer_move(1.0, 0.0);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            headless.refresh();
        }));
        assert!(unwound.is_err(), "the build unwound");
        assert_eq!(headless.core().seen, [("build", 1, 0)]);
        assert_eq!(headless.core().woken(), 1, "woken on the unwind");
        assert_eq!(wake_defer::counts().held, 0);
        readings.assert_made_at(wake_defer::Exit::Unwind, 1, "the unwind");
        let (count, waker) = counter();
        wake_defer::wake(waker);
        assert_eq!(count.0.load(Ordering::Relaxed), 1, "no scope is open");
    }

    /// The core's wake check runs app code outside the scope (an idle tick
    /// opens none): a send there wakes at once, and on a thread marked
    /// `FramePath::Ui` it is counted, so a test or the probe can find any.
    #[test]
    fn a_send_in_the_wake_check_wakes_at_once_and_is_counted_on_a_ui_thread() {
        let _ui = kui_types::FramePath::Ui.enter();
        let mut headless = waking_loop(Sends {
            next_wake: true,
            ..Sends::default()
        });
        let before = wake_defer::counts();
        headless.next_refresh();
        headless.refresh();
        let core = headless.core();
        assert!(!core.seen.is_empty(), "the wake check ran");
        assert!(
            core.seen
                .iter()
                .all(|&(at, held, _)| at == "next_wake" && held == 0),
            "made at once: {:?}",
            core.seen
        );
        let sends = core.seen.len();
        assert_eq!(core.woken(), sends);
        let after = wake_defer::counts();
        assert_eq!(after.direct_on_ui - before.direct_on_ui, sends as u64);
        assert_eq!(after.deferred, before.deferred);
    }

    /// A pointer move each refresh for `refreshes` refreshes.
    fn move_each_refresh(headless: &mut HeadlessLoop, refreshes: u16) {
        for x in 0..refreshes {
            headless.next_refresh();
            headless.pointer_move(f32::from(x), 0.0);
            headless.run_refresh();
        }
    }

    /// Refreshes with no input: the loop goes idle.
    fn idle(headless: &mut HeadlessLoop, refreshes: u16) {
        for _ in 0..refreshes {
            headless.next_refresh();
            headless.run_refresh();
        }
    }

    fn pace_counts(headless: &HeadlessLoop) -> kui_frame::PaceCounts {
        headless.window_loop.pacer().counts()
    }

    /// With no pre-warm (the default, and the `host/` rows' loop), every
    /// frame is told warm (F-841); its starts are still marked, which a
    /// link with no hook only arms.
    #[test]
    fn a_loop_with_no_prewarm_starts_every_frame_warm() {
        let mut headless = paced_loop();
        move_each_refresh(&mut headless, 64);
        assert!(headless.marks() >= 32, "{}", headless.marks());
        assert_eq!(pace_counts(&headless).unwarmed_starts, 0);
        #[cfg(feature = "metrics")]
        assert_eq!(
            headless.prewarm_counts(),
            crate::graphics::prewarm::PrewarmCounts::default()
        );
    }

    /// A pre-warm whose hook never runs: each paced frame's start is marked
    /// on the link, and its frames start unwarmed (the pacer's side of a
    /// hook that never warms). Idle, nothing is marked.
    #[test]
    fn a_prewarm_that_never_warms_marks_each_start_and_starts_unwarmed() {
        let mut headless = paced_loop().with_never_warming_prewarm();
        move_each_refresh(&mut headless, 64);
        let (marks, counts) = (headless.marks(), pace_counts(&headless));
        assert!(marks >= 32, "{marks} marks");
        assert!(counts.unwarmed_starts >= 32, "{counts:?}");
        #[cfg(feature = "metrics")]
        {
            let prewarm = headless.prewarm_counts();
            assert_eq!(
                prewarm.unwarmed.get(Unwarmed::LostToFrame)
                    + prewarm.unwarmed.get(Unwarmed::NoMark),
                counts.unwarmed_starts,
                "{prewarm:?}"
            );
            assert_eq!(prewarm.start_waits, 0, "{prewarm:?}");
        }
        idle(&mut headless, 32);
        let after = headless.marks();
        idle(&mut headless, 64);
        assert_eq!(headless.marks(), after, "an idle window marks nothing");
    }

    /// A pre-warm whose hook commits as each start is marked: one commit a
    /// frame, and once warm every frame starts warm, waits for nothing and
    /// repeats nothing.
    #[test]
    fn a_prewarm_that_warms_each_start_starts_every_frame_warm() {
        let mut headless = HeadlessLoop::paced_prewarmed(PERIOD, GPU);
        move_each_refresh(&mut headless, 64);
        let (marks, warmed) = (headless.marks(), headless.warmed());
        let unwarmed = pace_counts(&headless).unwarmed_starts;
        move_each_refresh(&mut headless, 64);
        assert_eq!(headless.marks() - marks, 64);
        assert_eq!(headless.warmed() - warmed, 64);
        assert_eq!(pace_counts(&headless).unwarmed_starts, unwarmed);
        #[cfg(feature = "metrics")]
        {
            let counts = headless.prewarm_counts();
            assert_eq!(counts.start_waits, 0, "{counts:?}");
        }
        idle(&mut headless, 32);
        let after = headless.warmed();
        idle(&mut headless, 64);
        assert_eq!(headless.warmed(), after, "an idle window warms nothing");
    }

    /// Low Power Mode switches the pre-warm off, at the start and at run
    /// time: no start is marked and frames are told warm.
    #[test]
    fn low_power_mode_switches_the_prewarm_off() {
        let mut headless = paced_loop()
            .with_never_warming_prewarm()
            .with_activity_flags(false, true);
        move_each_refresh(&mut headless, 64);
        assert_eq!(headless.marks(), 0);
        assert_eq!(pace_counts(&headless).unwarmed_starts, 0);
        let mut headless = paced_loop().with_never_warming_prewarm();
        move_each_refresh(&mut headless, 32);
        assert!(headless.marks() > 0);
        headless.send(WindowEvent::SystemPreferencesChanged {
            reduce_motion: false,
            low_power: true,
        });
        move_each_refresh(&mut headless, 2);
        let (marks, unwarmed) = (headless.marks(), pace_counts(&headless).unwarmed_starts);
        move_each_refresh(&mut headless, 64);
        assert_eq!(headless.marks(), marks, "marked in Low Power Mode");
        assert_eq!(pace_counts(&headless).unwarmed_starts, unwarmed);
    }

    /// The previous frame predicted still on the GPU the hook's lead
    /// (`HOOK_LEAD`) before a frame's start leaves it unmarked and told warm
    /// (F-841 D3): a G-time of nearly the period (each frame leaves the
    /// GPU 250 us before the next one's start, inside `HOOK_LEAD`),
    /// predicted while the pre-warm is off (Low Power Mode), then the
    /// pre-warm switched on.
    /// Frames one period apart are skipped; one the pacer starts a period
    /// later finds the GPU idle and is marked. Without D3 every frame is
    /// marked: with a G-time this long the pacer's unwarmed frames repeat
    /// their cost and switch the pre-warm off within a few frames.
    #[test]
    fn a_frame_after_one_still_on_the_gpu_is_not_prewarmed() {
        let gpu = PERIOD - HOOK_LEAD + Duration::from_micros(50);
        let mut headless = HeadlessLoop::paced_with_core(PERIOD, gpu, |_| StubCore::new())
            .with_never_warming_prewarm()
            .with_activity_flags(false, true);
        move_each_refresh(&mut headless, 32);
        assert!(headless.window_loop.pacer().gpu_prediction().is_some());
        let marks = headless.marks();
        headless.send(WindowEvent::SystemPreferencesChanged {
            reduce_motion: false,
            low_power: false,
        });
        move_each_refresh(&mut headless, 4);
        let counts = pace_counts(&headless);
        assert_eq!(counts.unwarmed_starts, 0, "{counts:?}");
        assert_eq!(
            headless.marks(),
            marks,
            "frames a period apart are not marked"
        );
        #[cfg(feature = "metrics")]
        assert!(
            headless.prewarm_counts().busy_skips >= 3,
            "{:?}",
            headless.prewarm_counts()
        );
    }
}
