//! `WindowLoop<U>`: a window's frame loop, on the window's frame thread.
//!
//! The loop owns the window's frame scheduler ([`FrameScheduler`]), its
//! link to the display ([`LinkControl`]), its surface ([`Present`]) and the
//! frame records ([`FrameTimings`]). A UI core ([`UiCore`]) owns what the
//! window shows: the loop hands it the window's events, asks it to build a
//! frame when the scheduler says to produce one, and has it draw that frame
//! onto the drawable it acquired.
//!
//! One iteration:
//! 1. take the channel bits ([`WakeSlot::take_channels`]); `SHUTDOWN`, or a
//!    channel whose senders all dropped, ends the loop;
//! 2. drain a bounded batch of window events, coalesced, into the core and
//!    the scheduler;
//! 3. read the presented times that arrived and join each to its frame: the
//!    exact presented time goes to the scheduler, the display depth and the
//!    learned latch reserve (L5) follow from them;
//! 4. take the other wake bits (link tick, armed deadline, lane requests);
//! 5. post the re-produce a transient present failure owes, once due (H-3);
//! 6. read the core's own next wake ([`UiCore::next_wake`]);
//! 7. step the scheduler: produce a frame now, or arm the deadline it waits
//!    for, or go idle; start or stop the link as the scheduler wants;
//! 8. park on the wake slot.
//!
//! A frame: stamp `ProduceStart`; the core builds it; stamp `Published`;
//! acquire the drawable (Fifo blocks here until the swapchain frees one)
//! and stamp `Acquired`; the core encodes onto it; the surface finishes,
//! submits and presents it, stamped `Encoded`, `Submitted` and
//! `PresentCalled`. The frame's costs (u, then r and the GPU's g) go to the
//! scheduler's late-latch estimator through [`StageCostJoin`].
//!
//! The produce and the present run on one thread: there is no mailbox
//! between them, so the stamps a two-thread loop took at the hand-off
//! (`Dequeued`, `TakeLatest`, `DamageDiffed`) are not taken.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::link_thread::LinkControl;
use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings, stamp_ns};
use kui_frame::{
    ActivityState, Clock, ControlFlow, Decision, FrameDemand, FrameScheduler, GpuTerm, JoinedCosts,
    LATCH_RESERVE, Lane, Presented, Produce, RenderCost, SchedulerConfig, SchedulerEvent,
    SlotOutcome, StageCostJoin, SystemClock,
};

use super::wake::{WakeReason, WakeSlot};
use crate::event::{CoalescedWindowEventDrain, TryRecvError, WindowEvent, WindowEventRx};
use crate::graphics::GpuCostSample;
use crate::graphics::surface::{DrawablePresented, Presentation, SurfaceFrame, WindowSurface};
use crate::input::InputEvent;

/// What a window shows, and how it answers its events: the UI core a
/// [`WindowLoop`] drives. `T` is what a frame draws onto: the surface's
/// drawable and encoder ([`SurfaceFrame`]) for a window.
pub trait UiCore<T = SurfaceFrame>: Send + 'static {
    /// One window event, at the loop's clock sample `now`. Returns whether
    /// it changed what the window shows. Input is scheduled whatever this
    /// returns (the scheduler times pointer input); other events (a theme,
    /// a background) ask for a frame only when this returns `true`.
    fn event(&mut self, event: &WindowEvent, now: Instant) -> bool;

    /// When the core next needs a frame of its own accord (an animation, a
    /// timer): `Continue` for every slot, `WaitUntil(t)` for the first frame
    /// at or after `t`, `Break` for none. Read on every iteration.
    fn next_wake(&mut self, now: Instant) -> ControlFlow {
        let _ = now;
        ControlFlow::Break
    }

    /// Build the frame the scheduler asked for. Returns `false` when it
    /// shows nothing new: the loop then presents nothing.
    fn build(&mut self, frame: &FrameContext) -> bool;

    /// Draw the frame just built onto the drawable.
    fn encode(&mut self, target: &mut T);

    /// The frame's present call returned. `record` holds every stamp the
    /// loop took for it, and its present-call lower bound as its presented
    /// time.
    fn presented_call(&mut self, record: &FrameTimings) {
        let _ = record;
    }

    /// The frame's drawable reported its presented time (macOS), or that it
    /// was never shown (`None`).
    fn presented(&mut self, frame_id: u64, at: Option<Instant>) {
        let _ = (frame_id, at);
    }

    /// The frame was built but not presented: its drawable acquire failed.
    fn skipped(&mut self, frame_id: u64, outcome: SlotOutcome) {
        let _ = (frame_id, outcome);
    }

    /// The loop ends: the window closed or the host shut it down.
    fn finish(&mut self) {}
}

/// The frame the scheduler asked a core to build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameContext {
    /// The frame's id: one more than the last frame's.
    pub frame_id: u64,
    /// The scheduler's decision: the frame's slot, its target refresh, its
    /// budget and its latch point.
    pub produce: Produce,
}

/// A window's swapchain, as the loop drives it. [`WindowSurface`] is the
/// window's; a test drives the loop with a fake one.
pub trait Present: Send + 'static {
    /// What a frame draws onto.
    type Target;

    /// Acquire the next drawable and hold it.
    fn acquire(&mut self) -> Result<(), SlotOutcome>;

    /// Draw the held drawable through `encode`, then finish, submit and
    /// present it.
    fn present(
        &mut self,
        frame_id: Option<u64>,
        encode: impl FnOnce(&mut Self::Target),
    ) -> Result<Presentation, SlotOutcome>;

    /// Drop a held drawable without presenting it.
    fn drop_acquired(&mut self);

    /// Resize to `width` by `height` device pixels.
    fn resize(&mut self, width: u32, height: u32);

    /// The swapchain's frame latency.
    fn frame_latency(&self) -> u32;

    /// Hand each presented reading that arrived to `each`; returns how many
    /// the ring dropped unread.
    fn drain_presented(&mut self, each: impl FnMut(DrawablePresented)) -> u64;
}

impl Present for WindowSurface {
    type Target = SurfaceFrame;

    fn acquire(&mut self) -> Result<(), SlotOutcome> {
        Self::acquire(self)
    }

    fn present(
        &mut self,
        frame_id: Option<u64>,
        encode: impl FnOnce(&mut SurfaceFrame),
    ) -> Result<Presentation, SlotOutcome> {
        Self::present(self, frame_id, encode)
    }

    fn drop_acquired(&mut self) {
        Self::drop_acquired(self);
    }

    fn resize(&mut self, width: u32, height: u32) {
        Self::resize(self, width, height);
    }

    fn frame_latency(&self) -> u32 {
        Self::frame_latency(self)
    }

    fn drain_presented(&mut self, each: impl FnMut(DrawablePresented)) -> u64 {
        Self::drain_presented(self, each)
    }
}

/// What a [`WindowLoop`] is made from.
pub struct WindowLoopParts<U, P> {
    /// The UI core.
    pub core: U,
    /// The window's surface.
    pub presenter: P,
    /// The slot the loop parks on. The link's sink and the event channel's
    /// waker are this slot.
    pub wake: Arc<WakeSlot>,
    /// The window's event channel.
    pub events: WindowEventRx,
    /// The window's link, registered with this slot as its sink.
    pub link: Box<dyn LinkControl>,
    /// The display's refresh period, which seeds the scheduler.
    pub period: Duration,
    /// Whether the window is covered when the loop starts: a new window is,
    /// until the system reports it visible (macOS refuses a drawable until
    /// then).
    pub occluded: bool,
}

/// Events drained per iteration before a frame (the rest wait for the next
/// iteration, which a full batch wakes).
pub const MAX_EVENTS_PER_FRAME: usize = 64;

/// A window's frame loop. See the module doc.
pub struct WindowLoop<U, P = WindowSurface>
where
    P: Present,
    U: UiCore<P::Target>,
{
    core: U,
    presenter: P,
    wake: Arc<WakeSlot>,
    events: WindowEventRx,
    event_batch: Vec<WindowEvent>,
    link: Box<dyn LinkControl>,
    link_running: bool,
    clock: Box<dyn Clock>,
    scheduler: FrameScheduler,
    activity: ActivityState,
    /// The deadline armed on the link.
    armed: Option<Instant>,
    retry: RetryBackoff,
    /// A frame was presented: a later failure is not a first frame's.
    presented_any: bool,
    next_frame_id: u64,
    cost_join: StageCostJoin,
    presented: PresentedTimes,
    #[cfg(feature = "metrics")]
    timings: Option<Arc<crate::metrics::window_timings::WindowTimings>>,
}

impl<U, P> WindowLoop<U, P>
where
    P: Present,
    U: UiCore<P::Target>,
{
    /// Make the loop on the system clock.
    pub fn new(parts: WindowLoopParts<U, P>) -> Self {
        Self::with_clock(parts, Box::new(SystemClock))
    }

    /// Make the loop on `clock` (tests drive it on a manual clock).
    pub fn with_clock(parts: WindowLoopParts<U, P>, clock: Box<dyn Clock>) -> Self {
        let mut scheduler = FrameScheduler::new(SchedulerConfig {
            period: parts.period,
            idle_slots_before_stop: 2,
            latch_reserve: LATCH_RESERVE,
        });
        // A CVDisplayLink's ticks arrive 0.50 to 0.74 T after their vsync,
        // so its window starts each slot at its vsync instead of waiting a
        // quarter period for a tick that cannot come in time.
        scheduler.set_tick_arrival(parts.link.tick_arrival());
        let activity = ActivityState {
            occluded: parts.occluded,
            ..ActivityState::ACTIVE
        };
        scheduler.observe(SchedulerEvent::Activity(activity));
        scheduler.observe(SchedulerEvent::Geometry);
        Self {
            core: parts.core,
            presenter: parts.presenter,
            wake: parts.wake,
            events: parts.events,
            event_batch: Vec::with_capacity(MAX_EVENTS_PER_FRAME),
            link: parts.link,
            link_running: false,
            clock,
            scheduler,
            activity,
            armed: None,
            retry: RetryBackoff::default(),
            presented_any: false,
            next_frame_id: 1,
            cost_join: StageCostJoin::new(),
            presented: PresentedTimes::new(),
            #[cfg(feature = "metrics")]
            timings: None,
        }
    }

    /// Record the loop's frames and wakes in `timings` (`metrics`).
    #[cfg(feature = "metrics")]
    #[must_use]
    pub fn with_timings(
        mut self,
        timings: Arc<crate::metrics::window_timings::WindowTimings>,
    ) -> Self {
        self.timings = Some(timings);
        self
    }

    /// The UI core.
    pub const fn core(&self) -> &U {
        &self.core
    }

    /// The slot the loop parks on.
    pub const fn wake(&self) -> &Arc<WakeSlot> {
        &self.wake
    }

    /// Run the loop on `thread`, a frame thread of its own at
    /// user-interactive QoS. With `metrics`, the loop first records whether
    /// the thread got its QoS class.
    pub fn spawn(
        self,
        thread: super::ui_thread::UiThread,
    ) -> std::io::Result<super::ui_thread::UiThreadHandle>
    where
        U: Send,
    {
        let wake = Arc::clone(&self.wake);
        thread.spawn_with(wake, move |qos_ok| {
            #[cfg(feature = "metrics")]
            if let Some(timings) = &self.timings {
                timings.note_qos(qos_ok);
            }
            #[cfg(not(feature = "metrics"))]
            let _ = qos_ok;
            self.run();
        })
    }

    /// Run until the window closes or the host signals `SHUTDOWN`.
    pub fn run(mut self) {
        while self.iterate() {
            self.wake.wait();
        }
        self.finish();
    }

    /// One iteration, up to the park. `false` when the loop must end.
    pub fn iterate(&mut self) -> bool {
        let now = self.clock.now();
        // The channel bits first: a send after this take sets its bit
        // again, so no park misses a queued event.
        let channels = self.wake.take_channels();
        if channels.contains(WakeReason::SHUTDOWN) {
            return false;
        }
        if !self.drain_events(now) {
            return false;
        }
        self.settle_presented();
        self.observe_wake(now);
        if self.retry.take_due(now) {
            self.demand(Lane::Paint);
        }
        let flow = self.core.next_wake(now);
        self.scheduler.observe(SchedulerEvent::Registrations(flow));
        loop {
            let now = self.clock.now();
            match self.scheduler.step(now) {
                Decision::Produce(produce) => self.produce(&produce, now),
                Decision::WaitUntil(at) => {
                    // A re-produce or a presented reading owed before `at`
                    // wakes the loop too.
                    let at = [self.retry.due(), self.presented.reading_due()]
                        .into_iter()
                        .flatten()
                        .fold(at, Instant::min);
                    self.arm(at);
                    break;
                }
                Decision::Idle => {
                    match [self.retry.due(), self.presented.reading_due()]
                        .into_iter()
                        .flatten()
                        .min()
                    {
                        Some(due) => self.arm(due),
                        None => self.disarm(),
                    }
                    break;
                }
            }
        }
        self.sync_link();
        true
    }

    /// End the loop: stop the link, drop a held drawable, tell the core.
    pub fn finish(mut self) {
        self.link.stop();
        self.presenter.drop_acquired();
        self.core.finish();
    }

    /// Drain a bounded, coalesced batch of window events. `false` when every
    /// sender dropped (the window closed).
    #[allow(
        clippy::iter_with_drain,
        reason = "`drain(..)` keeps the batch's storage for the next batch; \
                  `into_iter()` would free it and the next batch would allocate"
    )]
    fn drain_events(&mut self, now: Instant) -> bool {
        let first = match self.events.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        };
        let mut drain =
            CoalescedWindowEventDrain::with_output(std::mem::take(&mut self.event_batch));
        drain.push(first);
        let mut drained = 1;
        while drained < MAX_EVENTS_PER_FRAME {
            match self.events.try_recv() {
                Ok(event) => {
                    drain.push(event);
                    drained += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The last sender's `EVENT` bit was taken with this
                    // batch's: set it again, so the next wait returns at
                    // once and the next iteration sees the disconnect.
                    self.wake.signal(WakeReason::EVENT);
                    break;
                }
            }
        }
        if drained == MAX_EVENTS_PER_FRAME
            && (!self.events.is_empty() || self.events.is_disconnected())
        {
            // The budget left events queued: wake the next iteration.
            self.wake.signal(WakeReason::EVENT);
        }
        let (mut events, _stats) = drain.finish();
        for event in events.drain(..) {
            self.process_event(&event, now);
        }
        self.event_batch = events;
        true
    }

    /// Tell the core and the scheduler what one event means.
    fn process_event(&mut self, event: &WindowEvent, now: Instant) {
        let changed = self.core.event(event, now);
        match event {
            WindowEvent::Resized { geometry } | WindowEvent::ScaleFactorChanged { geometry } => {
                let (width, height) = geometry.physical_size();
                self.presenter.resize(width, height);
                self.scheduler.observe(SchedulerEvent::Geometry);
            }
            WindowEvent::RedrawRequested => self.demand(Lane::Paint),
            WindowEvent::Occluded { occluded } => {
                if self.activity.occluded == *occluded {
                    return;
                }
                self.set_activity(ActivityState {
                    occluded: *occluded,
                    ..self.activity
                });
                if !*occluded {
                    // The swapchain's back buffer is stale: a geometry
                    // frame repaints it.
                    self.scheduler.observe(SchedulerEvent::Geometry);
                }
            }
            WindowEvent::ThemeChanged { .. } => {
                if changed {
                    self.demand(Lane::Rebuild);
                }
            }
            WindowEvent::Background { .. } => self.scheduler.observe(SchedulerEvent::Geometry),
            WindowEvent::FrameIntervalChanged { interval } => {
                self.scheduler.observe(SchedulerEvent::Period(*interval));
                self.link.set_period(*interval);
            }
            WindowEvent::Input(input) => {
                match input {
                    InputEvent::WindowFocusGained { .. } => self.set_key(true),
                    InputEvent::WindowFocusLost { .. } => self.set_key(false),
                    _ => {}
                }
                let pointer = matches!(
                    input,
                    InputEvent::MouseMoved { .. }
                        | InputEvent::MouseLeft { .. }
                        | InputEvent::WindowPointerEntered { .. }
                );
                let timestamp = input.timestamp();
                self.input(timestamp.instant, timestamp.received, pointer);
            }
            WindowEvent::PointerSignal(signal) => {
                let timestamp = signal.timestamp();
                self.input(timestamp.instant, timestamp.received, true);
            }
            WindowEvent::PointerGesture(gesture) => {
                let timestamp = gesture.timestamp();
                self.input(timestamp.instant, timestamp.received, true);
            }
            WindowEvent::WheelSequence(sequence) => {
                let timestamp = sequence.timestamp();
                self.input(timestamp.instant, timestamp.received, true);
            }
        }
    }

    /// Input the OS saw at `at` and the main thread received at `received`.
    fn input(&mut self, at: Instant, received: Instant, pointer: bool) {
        self.scheduler.observe(SchedulerEvent::Input {
            at,
            received,
            pointer,
        });
    }

    /// The window became key, or stopped being key.
    fn set_key(&mut self, key: bool) {
        self.set_activity(ActivityState {
            key,
            ..self.activity
        });
    }

    /// Update the activity state; a change asks for one produce attempt.
    fn set_activity(&mut self, activity: ActivityState) {
        let changed = activity != self.activity;
        self.activity = activity;
        if activity.occluded {
            // Occlusion hands recovery to the un-occlude repaint (H-3).
            self.retry.reset();
        }
        self.scheduler.observe(SchedulerEvent::Activity(activity));
        if changed {
            self.demand(Lane::Paint);
        }
    }

    /// Content demand for `lane`.
    fn demand(&mut self, lane: Lane) {
        let mut demand = FrameDemand::EMPTY;
        demand.insert(lane);
        self.scheduler.observe(SchedulerEvent::Demand(demand));
    }

    /// Drain the wake bits into scheduler events.
    fn observe_wake(&mut self, now: Instant) {
        let reasons = self.wake.take();
        if reasons.is_empty() {
            return;
        }
        // Only the armed deadline's own wake clears it: one armed earlier
        // can come due after a take and before its `arm` replaced it.
        if reasons.contains(WakeReason::DEADLINE)
            && let Some(fired) = self.wake.take_deadline()
            && self.armed == Some(fired)
        {
            self.armed = None;
        }
        if reasons.contains(WakeReason::LINK)
            && let Some(tick) = self.wake.take_link()
        {
            self.scheduler.observe(SchedulerEvent::Link(tick));
            #[cfg(feature = "metrics")]
            if let Some(timings) = &self.timings {
                timings.note_link_tick(tick.timestamp, tick.period);
            }
        }
        let lanes = reasons.lanes();
        if !lanes.is_empty() {
            self.scheduler.observe(SchedulerEvent::Demand(lanes));
        }
        #[cfg(not(feature = "metrics"))]
        let _ = now;
        #[cfg(feature = "metrics")]
        if let Some(timings) = &self.timings {
            timings.note_wake(now);
        }
    }

    /// Build, acquire, encode and present one frame.
    fn produce(&mut self, produce: &Produce, now: Instant) {
        let frame_id = self.next_frame_id;
        self.next_frame_id += 1;
        let info = produce.info;
        let mut record = FrameTimings::new(frame_id);
        record.set_stamp(FrameStage::ProduceStart, now);
        record.set_link(info.begin, info.target, info.native_period);
        record.set_latch(produce.latch);
        let context = FrameContext {
            frame_id,
            produce: *produce,
        };
        if !self.core.build(&context) {
            // A clean frame reports no `Completed`: the scheduler counts it
            // as published, so it keeps its slot and cannot spin.
            #[cfg(feature = "metrics")]
            if let Some(timings) = &self.timings {
                timings.note_clean_skip(now);
            }
            return;
        }
        let published = self.clock.now();
        record.set_stamp(FrameStage::Published, published);
        let ui = published.saturating_duration_since(now);
        self.cost_join.note_ui(frame_id, ui);
        self.scheduler.observe(SchedulerEvent::Completed {
            published: Some(frame_id),
        });
        if let Err(outcome) = self.presenter.acquire() {
            self.skipped(frame_id, outcome, &mut record);
            return;
        }
        let acquired = self.clock.now();
        record.set_stamp(FrameStage::Acquired, acquired);
        let core = &mut self.core;
        let presentation = match self
            .presenter
            .present(Some(frame_id), |target| core.encode(target))
        {
            Ok(presentation) => presentation,
            Err(outcome) => {
                self.skipped(frame_id, outcome, &mut record);
                return;
            }
        };
        record.set_stamp(FrameStage::Encoded, presentation.encoded);
        record.set_stamp(FrameStage::Submitted, presentation.submitted);
        record.set_stamp(FrameStage::PresentCalled, presentation.present_called);
        record.outcome = FrameOutcome::Submitted;
        record.set_presented_lower_bound();
        // A present succeeded: the screen is current, so a retry still owed
        // is moot and the failure run is over (H-3).
        self.retry.reset();
        self.presented_any = true;
        let render_cost = RenderCost {
            render: presentation
                .present_called
                .saturating_duration_since(acquired),
            present_call: presentation
                .present_called
                .saturating_duration_since(presentation.submitted),
        };
        let term = gpu_term(presentation.gpu_cost, self.scheduler.budgets().gpu);
        let joined = self
            .cost_join
            .note_render(frame_id, Some(render_cost), term);
        self.scheduler.observe(SchedulerEvent::Presented(Presented {
            frame_id,
            at: presentation.present_called,
            exact: false,
            render_cost: Some(render_cost),
        }));
        self.feed_joined(joined);
        if let Some(newest) = presentation.gpu_newest {
            let cap = self.scheduler.config().period;
            let joined = self.cost_join.note_gpu(newest.frame_id, newest.cost, cap);
            self.feed_joined(joined);
        }
        if let Some(drawable_id) = presentation.drawable_id {
            self.presented.note(
                frame_id,
                drawable_id,
                &info,
                presentation.present_called,
                self.presenter.frame_latency(),
            );
        }
        self.core.presented_call(&record);
        #[cfg(feature = "metrics")]
        if let Some(timings) = &self.timings {
            timings.note_produced(now);
            timings.commit_frame(record);
        }
    }

    /// A frame built but not presented.
    fn skipped(&mut self, frame_id: u64, outcome: SlotOutcome, record: &mut FrameTimings) {
        record.outcome = if outcome == SlotOutcome::Occluded {
            FrameOutcome::SkippedOccluded
        } else {
            FrameOutcome::SkippedTransient
        };
        self.core.skipped(frame_id, outcome);
        // An occluded window owes no re-produce: its un-occlusion repaints.
        if outcome.is_transient() && !self.activity.occluded {
            let now = self.clock.now();
            let period = self.scheduler.config().period;
            if self.presented_any {
                self.retry.fail(now, period);
            } else {
                self.retry.fail_first_frame(now, period);
            }
        }
        #[cfg(feature = "metrics")]
        if let Some(timings) = &self.timings {
            timings.note_slot_outcome(outcome);
            timings.commit_frame(*record);
        }
    }

    /// Feed a frame the join completed to the late latch's estimator.
    fn feed_joined(&mut self, joined: Option<JoinedCosts>) {
        if let Some(joined) = joined {
            self.scheduler.observe(SchedulerEvent::StageCosts {
                u: joined.ui,
                r: joined.render,
                g: joined.gpu,
            });
        }
    }

    /// Join every presented reading that arrived to its frame; feed the
    /// newest exact one, and a new learned reserve, to the scheduler.
    fn settle_presented(&mut self) {
        let Self {
            presenter,
            presented,
            core,
            scheduler,
            ..
        } = self;
        #[cfg(feature = "metrics")]
        let timings = self.timings.as_deref();
        let dropped = presenter.drain_presented(|reading| {
            if reading.discarded {
                return;
            }
            let Some(frame_id) = presented.take(reading, scheduler) else {
                return;
            };
            core.presented(frame_id, reading.at);
            #[cfg(feature = "metrics")]
            if let Some(timings) = timings {
                use kui_frame::timings::DrawableReading;
                let drawable = reading.at.map_or(DrawableReading::Missing, |at| {
                    DrawableReading::Presented(stamp_ns(at))
                });
                match timings.ring().amend_presented(frame_id, drawable) {
                    Some(record) => timings.note_presented_glass(&record),
                    None => timings.note_presented_amend_missed(),
                }
            }
        });
        if let Some(reserve) = self.presented.settle() {
            self.scheduler
                .observe(SchedulerEvent::LatchReserve(reserve));
        }
        #[cfg(feature = "metrics")]
        if let Some(timings) = &self.timings
            && dropped > 0
        {
            timings.note_presented_dropped(dropped);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = dropped;
    }

    /// Arm the deadline on the link thread; re-arming replaces it there.
    fn arm(&mut self, at: Instant) {
        if self.armed != Some(at) {
            self.link.arm_deadline(at);
            self.armed = Some(at);
        }
    }

    /// Drop the deadline armed on the link.
    fn disarm(&mut self) {
        if self.armed.take().is_some() {
            self.link.disarm_deadline();
        }
    }

    /// Start or stop the link as the scheduler wants it.
    fn sync_link(&mut self) {
        let want = self.scheduler.wants_link();
        if want != self.link_running {
            if want {
                self.link.start();
            } else {
                self.link.stop();
            }
            self.link_running = want;
        }
    }
}

/// The GPU's time assumed for a frame when nothing was measured yet: an
/// estimate for a real frame, well under the GPU budget from 60 to 240 Hz.
const UNMEASURED_GPU_COST: Duration = Duration::from_micros(500);

/// Where the late latch takes a presented frame's GPU term g from
/// (G-time), by the sample at its present.
/// - A fresh ring: the frame's own measured GPU time, which arrives one to
///   four frames later; the join caps it at one period.
/// - A stale ring (a sentinel waiting without a sample): the GPU budget.
/// - Nothing measured: [`UNMEASURED_GPU_COST`], never above the budget.
fn gpu_term(sample: GpuCostSample, budget: Duration) -> GpuTerm {
    match sample {
        GpuCostSample::Fresh(_) => GpuTerm::Measured,
        GpuCostSample::Stale => GpuTerm::Fixed(budget),
        GpuCostSample::Unmeasured => GpuTerm::Fixed(UNMEASURED_GPU_COST.min(budget)),
    }
}

/// Refreshes the loop waits, with frames still waiting for their presented
/// readings, before it reads them with no frame: a reading comes one to
/// three refreshes after its present.
const READING_WAIT_REFRESHES: u32 = 4;

/// Presented frames waiting for their drawables' readings, the display
/// depth they give, and the learned latch reserve m (L5,
/// [`kui_frame::ReserveController`]), kept per (display, frame latency).
/// The controller takes a key at its first exact reading, so a window with
/// none (no Metal layer) keeps the scheduler's m.
///
/// Cost per presented frame: one table write when it is noted; per
/// reading, a scan of the 16-entry table, a depth sample and one reserve
/// outcome. No lock, no allocation.
struct PresentedTimes {
    join: kui_frame::PresentedJoin,
    depth: kui_frame::DisplayDepth,
    reserve: kui_frame::ReserveController,
    key: kui_frame::ReserveKey,
    reserve_armed: bool,
    depth_estimate: Option<i64>,
    published_reserve: Option<Duration>,
    /// The newest frame whose exact presented time went to the scheduler.
    newest_exact: u64,
    /// When the loop reads the readings with no frame, once per burst.
    reading_due: Option<Instant>,
}

impl PresentedTimes {
    const fn new() -> Self {
        Self {
            join: kui_frame::PresentedJoin::new(),
            depth: kui_frame::DisplayDepth::new(),
            reserve: kui_frame::ReserveController::new(),
            key: kui_frame::ReserveKey {
                display: 0,
                frame_latency: 0,
            },
            reserve_armed: false,
            depth_estimate: None,
            published_reserve: None,
            newest_exact: 0,
            reading_due: None,
        }
    }

    /// When the loop must wake to read the readings of frames that wait
    /// for them.
    fn reading_due(&self) -> Option<Instant> {
        self.reading_due.filter(|_| !self.join.is_empty())
    }

    /// Remember a presented frame's drawable, with the refresh it aimed at
    /// and its present call's return. A change of frame latency resets the
    /// depth and the reserve's key.
    fn note(
        &mut self,
        frame_id: u64,
        drawable_id: u64,
        info: &kui_frame::FrameInfo,
        present_called: Instant,
        frame_latency: u32,
    ) {
        if frame_latency != self.key.frame_latency {
            self.depth.reset();
            self.depth_estimate = None;
            self.key.frame_latency = frame_latency;
            self.reserve_armed = false;
        }
        let period_ns = u64::try_from(info.native_period.as_nanos()).unwrap_or(u64::MAX);
        self.reading_due = Some(present_called + info.native_period * READING_WAIT_REFRESHES);
        let _given_up = self.join.note(kui_frame::PendingPresent {
            frame_id,
            drawable_id,
            target_ns: stamp_ns(info.target),
            period_ns,
            deadline_ns: stamp_ns(info.deadline),
            present_returned_ns: stamp_ns(present_called),
        });
    }

    /// Join one reading to its frame: feed an exact one to the depth and
    /// the reserve, and the newest exact one to `scheduler`. Returns the
    /// frame's id, or `None` for a drawable no frame waits for.
    fn take(&mut self, reading: DrawablePresented, scheduler: &mut FrameScheduler) -> Option<u64> {
        let pending = self.join.take(reading.drawable_id)?;
        let Some(at) = reading.at else {
            return Some(pending.frame_id);
        };
        if pending.frame_id > self.newest_exact {
            self.newest_exact = pending.frame_id;
            scheduler.observe(SchedulerEvent::Presented(Presented {
                frame_id: pending.frame_id,
                at,
                exact: true,
                render_cost: None,
            }));
        }
        let presented_ns = stamp_ns(at);
        if let Some(refreshes) =
            kui_frame::refreshes_after_target(presented_ns, pending.target_ns, pending.period_ns)
        {
            self.depth.sample(refreshes);
        }
        if !self.reserve_armed && pending.period_ns > 0 {
            self.reserve_armed = true;
            self.reserve
                .follow(self.key, Duration::from_nanos(pending.period_ns), None);
        }
        if self.reserve_armed {
            self.reserve.observe(
                &kui_frame::PresentedOutcome {
                    presented_ns,
                    exact: true,
                    target_ns: pending.target_ns,
                    deadline_ns: pending.deadline_ns,
                    present_returned_ns: pending.present_returned_ns,
                    period_ns: pending.period_ns,
                },
                self.depth_estimate,
            );
        }
        Some(pending.frame_id)
    }

    /// After a drain: refresh the depth estimate, end the burst's timed
    /// read once nothing waits, and return a new m to schedule with.
    fn settle(&mut self) -> Option<Duration> {
        self.depth_estimate = self.depth.estimate();
        if self.join.is_empty() {
            self.reading_due = None;
        }
        let m = self
            .reserve
            .reserve_to_schedule()
            .filter(|_| self.reserve_armed)?;
        (self.published_reserve != Some(m)).then(|| {
            self.published_reserve = Some(m);
            m
        })
    }
}

/// The longest wait between two re-produce requests of one failure run,
/// in native periods (H-3). An estimate: a present failure that outlasts
/// it costs one extra frame per this many periods.
const RETRY_BACKOFF_CAP_SLOTS: u32 = 32;

/// A failure run ends after this many native periods without a failure
/// (an estimate).
const RETRY_FORGET_SLOTS: u32 = 64;

/// How long a window's first frame is retried every native period before
/// its failures back off as any other's: wgpu refuses a drawable until the
/// system reports the window visible, which took 12.5 ms for an opaque
/// window and about 158 ms for a transparent one (one machine, measured).
const FIRST_FRAME_FLAT_RETRY: Duration = Duration::from_millis(250);

/// When the re-produce a transient present failure owes is due (H-3).
///
/// The first failure of a run is retried at once; each further one waits
/// 1, 2, 4, 8, 16, then 32 native periods. A present or occlusion ends the
/// run, and so do 64 periods without a failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RetryBackoff {
    /// Failures in the current run.
    failures: u32,
    /// When the run's last failure arrived.
    last: Option<Instant>,
    /// When the owed re-produce is due, if one is owed.
    due: Option<Instant>,
    /// When the run's first failure of a window's first frame arrived.
    flat_since: Option<Instant>,
}

impl RetryBackoff {
    /// A transient failure arrived at `now`; `period` is the native period.
    /// Returns when the owed re-produce is due.
    fn fail(&mut self, now: Instant, period: Duration) -> Instant {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) >= period * RETRY_FORGET_SLOTS)
        {
            self.failures = 0;
        }
        let slots = match self.failures {
            0 => 0,
            n => (1_u32 << (n - 1).min(31)).min(RETRY_BACKOFF_CAP_SLOTS),
        };
        self.failures = self.failures.saturating_add(1);
        self.last = Some(now);
        let due = now + period * slots;
        let due = self.due.map_or(due, |owed| owed.min(due));
        self.due = Some(due);
        due
    }

    /// A failure of the window's first frame: retried at once, then one
    /// native period after each repeat, for [`FIRST_FRAME_FLAT_RETRY`] from
    /// the run's first such failure; after that, as [`Self::fail`].
    fn fail_first_frame(&mut self, now: Instant, period: Duration) -> Instant {
        let since = *self.flat_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= FIRST_FRAME_FLAT_RETRY {
            return self.fail(now, period);
        }
        let due = if self.last.is_some() {
            now + period
        } else {
            now
        };
        self.last = Some(now);
        let due = self.due.map_or(due, |owed| owed.min(due));
        self.due = Some(due);
        due
    }

    /// Whether the owed re-produce is due at `now`. It is owed once.
    fn take_due(&mut self, now: Instant) -> bool {
        if self.due.is_some_and(|due| due <= now) {
            self.due = None;
            return true;
        }
        false
    }

    /// When the owed re-produce is due, for the loop's deadline.
    const fn due(&self) -> Option<Instant> {
        self.due
    }

    /// A present succeeded, or the window was covered: nothing is owed.
    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kui_frame::link_thread::LinkControl;
    use kui_frame::{Clock, LinkSink, LinkTick, ManualClock, SlotOutcome};
    use parking_lot::Mutex;

    use super::*;
    use crate::app::stub_core::StubCore;
    use crate::event::{WindowEventTx, create_window_channel};
    use crate::graphics::GpuCostSample;
    use crate::input::EventTimestamp;

    const PERIOD: Duration = Duration::from_micros(8_333);

    /// What the loop asked of its link.
    #[derive(Debug, Default)]
    struct LinkLog {
        running: bool,
        starts: u32,
        stops: u32,
        armed: Option<Instant>,
    }

    struct FakeLink(Arc<Mutex<LinkLog>>);

    impl LinkControl for FakeLink {
        fn start(&self) {
            let mut log = self.0.lock();
            log.running = true;
            log.starts += 1;
        }
        fn stop(&self) {
            let mut log = self.0.lock();
            log.running = false;
            log.stops += 1;
        }
        fn arm_deadline(&self, at: Instant) {
            self.0.lock().armed = Some(at);
        }
        fn disarm_deadline(&self) {
            self.0.lock().armed = None;
        }
        fn set_period(&self, _period: Duration) {}
    }

    /// A surface whose drawables are numbered from 1 and whose steps read
    /// the test's clock. `fail` makes the next acquires fail.
    struct FakePresenter {
        clock: Arc<ManualClock>,
        next_drawable: u64,
        fail: Vec<SlotOutcome>,
        presented: Vec<u64>,
        readings: Vec<DrawablePresented>,
    }

    impl Present for FakePresenter {
        type Target = ();

        fn acquire(&mut self) -> Result<(), SlotOutcome> {
            match self.fail.pop() {
                Some(outcome) => Err(outcome),
                None => Ok(()),
            }
        }

        fn present(
            &mut self,
            frame_id: Option<u64>,
            encode: impl FnOnce(&mut ()),
        ) -> Result<Presentation, SlotOutcome> {
            encode(&mut ());
            let at = self.clock.now();
            self.presented.push(frame_id.unwrap_or(0));
            let drawable_id = self.next_drawable;
            self.next_drawable += 1;
            Ok(Presentation {
                encoded: at,
                submitted: at,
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

        fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) -> u64 {
            for reading in self.readings.drain(..) {
                each(reading);
            }
            0
        }
    }

    struct Rig {
        clock: Arc<ManualClock>,
        link: Arc<Mutex<LinkLog>>,
        events: WindowEventTx,
        wake: Arc<WakeSlot>,
        window_loop: WindowLoop<StubCore, FakePresenter>,
    }

    impl Rig {
        fn new(occluded: bool) -> Self {
            let clock = Arc::new(ManualClock::new(Instant::now()));
            let link = Arc::new(Mutex::new(LinkLog::default()));
            let wake = WakeSlot::new();
            let (events, events_rx) =
                create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
            let window_loop = WindowLoop::with_clock(
                WindowLoopParts {
                    core: StubCore::new(),
                    presenter: FakePresenter {
                        clock: Arc::clone(&clock),
                        next_drawable: 1,
                        fail: Vec::new(),
                        presented: Vec::new(),
                        readings: Vec::new(),
                    },
                    wake: Arc::clone(&wake),
                    events: events_rx,
                    link: Box::new(FakeLink(Arc::clone(&link))),
                    period: PERIOD,
                    occluded,
                },
                Box::new(SharedClock(Arc::clone(&clock))),
            );
            Self {
                clock,
                link,
                events,
                wake,
                window_loop,
            }
        }

        fn presented(&self) -> &[u64] {
            &self.window_loop.presenter.presented
        }

        fn tick(&mut self) {
            let now = self.clock.now();
            self.wake.tick(LinkTick {
                timestamp: now,
                target: now + PERIOD,
                period: PERIOD,
                native_period: PERIOD,
            });
        }

        /// Move the clock to the deadline the loop armed and deliver it.
        fn fire_armed(&mut self) {
            let at = self.link.lock().armed.expect("a deadline is armed");
            self.clock.set(at.max(self.clock.now()));
            self.wake.deadline(at);
        }

        fn pointer(&self, x: f32) {
            let now = self.clock.now();
            let timestamp = EventTimestamp::new(now, now, 0);
            self.events
                .send(WindowEvent::Input(InputEvent::MouseMoved {
                    x,
                    y: 0.0,
                    timestamp,
                }))
                .expect("queued");
        }
    }

    struct SharedClock(Arc<ManualClock>);

    impl Clock for SharedClock {
        fn now(&self) -> Instant {
            self.0.now()
        }
    }

    /// A new visible window presents its first frame at once, and the core
    /// builds and encodes it.
    #[test]
    fn a_visible_window_presents_its_first_frame() {
        let mut rig = Rig::new(false);
        assert!(rig.window_loop.iterate());
        assert_eq!(rig.presented(), &[1]);
        let core = rig.window_loop.core();
        assert_eq!(
            (core.built(), core.encoded(), core.presented_calls()),
            (1, 1, 1)
        );
    }

    /// A covered window builds nothing until it is reported visible; the
    /// report repaints it.
    #[test]
    fn a_covered_window_waits_for_its_visibility_report() {
        let mut rig = Rig::new(true);
        assert!(rig.window_loop.iterate());
        assert!(rig.presented().is_empty());
        rig.events
            .send(WindowEvent::Occluded { occluded: false })
            .expect("queued");
        assert!(rig.window_loop.iterate());
        assert_eq!(rig.presented(), &[1]);
    }

    /// A pointer move is a frame: the scheduler produces one for it, and
    /// the core sees the event first.
    #[test]
    fn a_pointer_move_presents_a_frame() {
        let mut rig = Rig::new(false);
        assert!(rig.window_loop.iterate());
        rig.clock.advance(PERIOD);
        rig.tick();
        assert!(rig.window_loop.iterate());
        let before = rig.presented().len();
        rig.clock.advance(PERIOD);
        rig.pointer(10.0);
        rig.tick();
        assert!(rig.window_loop.iterate());
        assert_eq!(rig.window_loop.core().events(), 1);
        assert_eq!(rig.presented().len(), before + 1, "the move was presented");
    }

    /// With nothing to show, the loop stops the link: an idle window takes
    /// no ticks.
    #[test]
    fn an_idle_window_stops_its_link() {
        let mut rig = Rig::new(false);
        assert!(rig.window_loop.iterate());
        for _ in 0..6 {
            rig.clock.advance(PERIOD);
            rig.tick();
            assert!(rig.window_loop.iterate());
        }
        let log = rig.link.lock();
        assert!(!log.running, "the link is stopped: {log:?}");
    }

    /// A drawable's presented time reaches the core under its frame's id.
    #[test]
    fn a_presented_reading_reaches_the_core_under_its_frame() {
        let mut rig = Rig::new(false);
        assert!(rig.window_loop.iterate());
        let at = rig.clock.now() + PERIOD;
        rig.window_loop.presenter.readings.push(DrawablePresented {
            drawable_id: 1,
            at: Some(at),
            discarded: false,
        });
        assert!(rig.window_loop.iterate());
        assert_eq!(rig.window_loop.core().last_presented(), Some((1, Some(at))));
    }

    /// A transient acquire failure is retried; the retry presents.
    #[test]
    fn a_failed_acquire_is_retried() {
        let mut rig = Rig::new(false);
        rig.window_loop
            .presenter
            .fail
            .push(SlotOutcome::SurfaceOutdated);
        assert!(rig.window_loop.iterate());
        assert!(rig.presented().is_empty());
        assert_eq!(rig.window_loop.core().skipped(), 1);
        rig.clock.advance(PERIOD);
        rig.tick();
        assert!(rig.window_loop.iterate());
        // The re-produce is content demand: it waits for the slot's latch
        // point, which the loop armed as its deadline.
        rig.fire_armed();
        assert!(rig.window_loop.iterate());
        assert_eq!(rig.presented().len(), 1, "the retry presented");
    }

    /// The loop ends when the window's channel closes, or on `SHUTDOWN`,
    /// and tells the core.
    #[test]
    fn the_loop_ends_when_its_channel_closes_or_on_shutdown() {
        let mut rig = Rig::new(false);
        assert!(rig.window_loop.iterate());
        drop(rig.events);
        assert!(!rig.window_loop.iterate());
        rig.window_loop.finish();
        assert!(rig.link.lock().stops >= 1);

        let rig = Rig::new(false);
        rig.wake.signal(WakeReason::SHUTDOWN);
        let mut window_loop = rig.window_loop;
        assert!(!window_loop.iterate());
    }
}
