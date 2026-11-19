//! Testing harness for a window's frame loop (KUI v2 V1 T0; `testing`).
//!
//! [`LoopHarness`] runs a real `WindowTask` (its `FrameStep`, `WakeSlot`,
//! `FrameScheduler` and event channel) with no winit window and no GPU. Its
//! host calls wait in the window's host-call cell until a test takes them,
//! and a counting presenter stands in for the compositor on a real render
//! thread. The loop runs on a UI thread of its own, as production's does,
//! inside a two-worker runtime it enters.
//! Each present the presenter counts returns a present-return instant, as
//! the compositor's does, so the render thread reports presented feedback
//! and a render cost the way production does. The caller supplies the
//! clock, the wake slot and the link, so a test can script both
//! (`ManualClock` and its own `LinkControl`) or use the process link
//! thread. [`HeadlessLoop`] runs the same `FrameStep` and scheduler with no
//! thread and no GPU, on a manual clock the caller moves.
//!
//! The render thread presents on its own schedule. A test that counts
//! presented frames takes its baseline with
//! [`LoopHarness::presented_through_published`], which waits for the newest
//! published frame to reach the presenter, and can stop the render thread
//! inside a present with [`LoopHarness::hold_presents`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use kui_frame::link_thread::LinkControl;
use kui_frame::{Clock, FrameKind, LinkSink, LinkTick, SlotOutcome};
use parking_lot::{Condvar, Mutex};
use tokio::sync::mpsc::error::TrySendError;

use crate::damage::FullDamageReason;
use crate::event::{
    ControlChannelsTx, QueueWaker, WindowEvent, WindowEventTx, create_control_channels,
    create_window_channel,
};
use crate::graphics::SurfaceFrameOutcome;
use crate::layout::{Rect, Size};
use crate::platform::{OsActivity, OsActivityCell};
use crate::render::{FrameSnapshot, RenderDeferrals};
use crate::scheduler::SchedulerBinding;
use crate::style::Color;
use crate::view_host::{ViewContainer, ViewFactory};
use crate::window::{LatencyProfile, WindowId, WindowSessionId};

use super::host_calls::{CountingSink, HostCallCell};
use super::render_thread::{
    FirstPresentHold, FirstPresentRelease, PresentFrame, RenderThread, RenderTimings,
};
use super::ui_thread::{UiThread, UiThreadExit, UiThreadHandle};
use super::wake::{WakeReason, WakeSlot};
use super::window_task::{NEW_WINDOW_FIRST_FRAME_ON_VISIBLE, WindowTask, WindowTaskParts};

pub use super::headless::{HeadlessConfig, HeadlessLink, HeadlessLoop};
pub use super::host_calls::{HostCalls, ImeArea};

/// One step the loop produced (published or clean).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProducedFrame {
    /// The scheduler slot.
    pub slot: u64,
    /// The scheduler's frame kind.
    pub kind: FrameKind,
    /// The loop's clock sample for the step.
    pub at: Instant,
    /// The frame's refresh period (`FrameInfo::period`).
    pub period: Duration,
    /// `false` for a clean step.
    pub published: bool,
    /// The window's `FrameStep::deferrals_total` after this step (FW1').
    pub deferrals_total: u64,
    /// The window's `FrameStep::stalled_deferrals` after this step (FW1'
    /// decision 19).
    pub stalled_deferrals: u64,
}

/// A frame the counting presenter received.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentedFrame {
    /// The snapshot's frame id.
    pub frame_id: u64,
    /// The snapshot's logical viewport.
    pub viewport: Size,
    /// The snapshot's render-stage budget r(T)
    /// (`FrameSnapshot::render_budget`).
    pub render_budget: Duration,
    /// The refresh the frame aims at (`FrameSnapshot::target`).
    pub target: Option<Instant>,
    /// The display's native period (`FrameSnapshot::native_period`).
    pub native_period: Duration,
    /// The background change the frame carried (`FrameSnapshot::background`).
    pub background: Option<Color>,
    /// The full damage the frame forced (`FrameSnapshot::force_full_damage`).
    pub force_full_damage: Option<FullDamageReason>,
}

/// What the loop has reported so far.
#[derive(Clone, Debug, Default)]
pub struct ProbeState {
    /// Loop iterations started.
    pub iterations: u64,
    /// Times the loop entered its wait.
    pub parks: u64,
    /// Parks with demand pending, no deadline armed and the link stopped:
    /// the HOST-15 shape. Must stay 0.
    pub parks_with_pending_unarmed: u64,
    /// Window events processed (before coalescing).
    pub events_processed: u64,
    /// Wake-slot takes that carried any reason: the wakes the loop handled.
    pub wakes: u64,
    /// Wakes that carried a link tick.
    pub link_ticks: u64,
    /// Wakes that carried an armed deadline.
    pub deadlines: u64,
    /// Wakes that carried a render-thread retry request.
    pub retries: u64,
    /// Wakes that carried a render deferral (`WakeReason::DEFERRED`).
    pub deferred_wakes: u64,
    /// Presented feedback the loop fed to its scheduler. The render thread
    /// stores the feedback without a wake, so this never adds to `wakes`.
    pub presented_feedback: u64,
    /// The frame id of the newest presented feedback the loop has fed to
    /// its scheduler.
    pub presented_through: Option<u64>,
    /// The frame id of the newest frame the loop published.
    pub published_through: Option<u64>,
    /// Whether the loop is in its wait now.
    pub parked: bool,
    /// Every step, in order.
    pub frames: Vec<ProducedFrame>,
}

/// Work a test runs on the loop's thread at its next park or iteration.
type ParkHook = Box<dyn FnOnce() + Send>;

/// The loop's report channel to a test.
#[derive(Default)]
pub struct LoopProbe {
    state: Mutex<ProbeState>,
    changed: Condvar,
    on_next_park: Mutex<Option<ParkHook>>,
    on_next_iteration: Mutex<Option<ParkHook>>,
}

impl LoopProbe {
    pub(crate) fn iteration(&self) {
        let hook = self.on_next_iteration.lock().take();
        if let Some(hook) = hook {
            hook();
        }
        let mut state = self.state.lock();
        state.iterations += 1;
        state.parked = false;
    }

    pub(crate) fn events(&self, count: u64) {
        self.state.lock().events_processed += count;
    }

    pub(crate) fn wake(&self, link: bool, deadline: bool, retry: bool) {
        let mut state = self.state.lock();
        state.wakes += 1;
        state.link_ticks += u64::from(link);
        state.deadlines += u64::from(deadline);
        state.retries += u64::from(retry);
    }

    pub(crate) fn deferred_wake(&self) {
        self.state.lock().deferred_wakes += 1;
        self.changed.notify_all();
    }

    pub(crate) fn presented(&self, frame_id: u64) {
        let mut state = self.state.lock();
        state.presented_feedback += 1;
        state.presented_through = Some(frame_id);
        drop(state);
        self.changed.notify_all();
    }

    /// Report a step. `published` is the frame id of the snapshot it
    /// published, `None` for a clean step.
    pub(crate) fn produced(&self, frame: ProducedFrame, published: Option<u64>) {
        let mut state = self.state.lock();
        state.frames.push(frame);
        if published.is_some() {
            state.published_through = published;
        }
        drop(state);
        self.changed.notify_all();
    }

    /// The frame id of the newest frame the loop published.
    fn published_through(&self) -> Option<u64> {
        self.state.lock().published_through
    }

    pub(crate) fn park(&self, pending_unarmed: bool) {
        // Taken before the call: the hook may signal the loop's wake slot.
        let hook = self.on_next_park.lock().take();
        if let Some(hook) = hook {
            hook();
        }
        let mut state = self.state.lock();
        state.parks += 1;
        state.parks_with_pending_unarmed += u64::from(pending_unarmed);
        state.parked = true;
        drop(state);
        self.changed.notify_all();
    }

    /// Run `hook` on the loop's thread at its next park, after its
    /// iteration's work and before its wait: what a signal that lands
    /// there does to the next iteration.
    pub fn on_next_park(&self, hook: impl FnOnce() + Send + 'static) {
        *self.on_next_park.lock() = Some(Box::new(hook));
    }

    /// Run `hook` on the loop's thread in its next iteration, just after
    /// its clock sample and before it takes any wake bit.
    pub fn on_next_iteration(&self, hook: impl FnOnce() + Send + 'static) {
        *self.on_next_iteration.lock() = Some(Box::new(hook));
    }

    /// A copy of the report.
    pub fn snapshot(&self) -> ProbeState {
        self.state.lock().clone()
    }

    /// Wait until `done` holds, up to `timeout`.
    pub fn wait_until(
        &self,
        timeout: Duration,
        done: impl Fn(&ProbeState) -> bool,
    ) -> Option<ProbeState> {
        let end = Instant::now() + timeout;
        let mut state = self.state.lock();
        loop {
            if done(&state) {
                return Some(state.clone());
            }
            let now = Instant::now();
            if now >= end {
                return None;
            }
            self.changed.wait_for(&mut state, end - now);
        }
    }
}

/// How to build a [`LoopHarness`].
pub struct LoopHarnessConfig {
    /// The loop's clock.
    pub clock: Arc<dyn Clock>,
    /// The window's wake slot; the link's sink.
    pub wake: Arc<WakeSlot>,
    /// The window's link.
    pub link: Box<dyn LinkControl>,
    /// The refresh period the scheduler starts with.
    pub period: Duration,
    /// The window's logical size.
    pub size: Size,
    /// Injected delay between the loop's decision and its wait (H08).
    pub park_delay: Duration,
}

/// What the test sent, named as the probe counts it.
#[derive(Clone, Copy, Default)]
struct Sent {
    events_processed: u64,
    link_ticks: u64,
    deadlines: u64,
}

/// How long a teardown waits for the loop's UI thread. A loop that has not
/// ended by then fails the test.
const JOIN_TIMEOUT: Duration = Duration::from_secs(10);

/// A running window frame loop with a counting presenter. Its host calls
/// wait in the harness until a test takes them ([`Self::take_host_calls`]).
pub struct LoopHarness {
    /// The runtime the loop's UI thread enters. It drops with the fields,
    /// after `Drop` joined the thread.
    _runtime: tokio::runtime::Runtime,
    /// `None` once [`Self::close`] dropped it.
    events: Option<WindowEventTx>,
    session_id: WindowSessionId,
    wake: Arc<WakeSlot>,
    scheduler: Arc<SchedulerBinding>,
    /// The window's host-call cell. The harness is its host and takes only
    /// when a test asks.
    host_calls: Arc<HostCallCell>,
    /// Counts the wakes the cell sent its host.
    host_call_sink: Arc<CountingSink>,
    probe: Arc<LoopProbe>,
    presented: Arc<Mutex<Vec<PresentedFrame>>>,
    transient_skips: Arc<AtomicU32>,
    defer_next: Arc<Mutex<Option<(Rect, bool)>>>,
    occluded_skips: Arc<AtomicU32>,
    present_gate: Arc<PresentGate>,
    /// Drawables the render thread requested (`PresentFrame::acquire`).
    acquires: Arc<AtomicU32>,
    /// The host's half of the held first present: the type the host
    /// itself calls (`WindowEntry::first_present`).
    first_present: FirstPresentHold,
    /// A clone that stays, for [`Self::first_present_waits`].
    first_present_probe: FirstPresentRelease,
    /// The loop's UI thread; `None` once joined.
    thread: Option<UiThreadHandle>,
    /// How many death notices the loop's UI thread sent: 1 after it
    /// unwound, 0 otherwise.
    deaths: Arc<AtomicU32>,
    /// The OS activity flags the loop reads at the top of every iteration,
    /// as the host's are (DLH-i).
    os_activity: Arc<OsActivityCell>,
    _control: ControlChannelsTx,
    sent: Sent,
    #[cfg(feature = "devtools")]
    devtools: crate::devtools::DevtoolsRequestTx,
}

impl LoopHarness {
    /// Build the window task for `view` and run its loop on a UI thread of
    /// its own, inside a two-worker multi-thread runtime, as production
    /// does. The thread has no exit notice.
    pub fn start(config: LoopHarnessConfig, view: ViewFactory) -> Self {
        Self::launch(config, view, None, false)
    }

    /// [`Self::start`] for a new window as the host opens one. On macOS it
    /// is shown and not yet reported visible: the loop builds its first
    /// frame at once, and the render thread presents nothing until the test
    /// sends `WindowEvent::Occluded { occluded: false }`, as the host does
    /// when the system reports the window visible.
    pub fn start_before_visible(config: LoopHarnessConfig, view: ViewFactory) -> Self {
        Self::launch(config, view, None, NEW_WINDOW_FIRST_FRAME_ON_VISIBLE)
    }

    /// [`Self::start`] with an exit notice on the loop's UI thread: `notice`
    /// runs once on that thread as its last act when the loop returns, once
    /// the host's handle reads the thread as ended
    /// (`UiThreadHandle::has_finished`), outside the runtime. Production's
    /// notice wakes the host there. On an unwind the harness's death notice
    /// runs in its place ([`Self::wait_for_death`]), as production's does.
    pub fn start_with_exit_notice(
        config: LoopHarnessConfig,
        view: ViewFactory,
        notice: Box<dyn FnOnce() + Send>,
    ) -> Self {
        Self::launch(config, view, Some(notice), false)
    }

    fn launch(
        config: LoopHarnessConfig,
        view: ViewFactory,
        on_exit: Option<Box<dyn FnOnce() + Send>>,
        first_frame_on_visible: bool,
    ) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("loop harness runtime");
        let container =
            ViewContainer::new(view, runtime.handle().clone(), Arc::clone(&config.wake));
        let scheduler = Arc::clone(container.scheduler());
        let (events, event_rx) =
            create_window_channel(Arc::clone(&config.wake) as Arc<dyn QueueWaker>);
        let (control, _control_rx) =
            create_control_channels(Arc::new(crate::event::wake_queue::NoHost));
        let presented = Arc::new(Mutex::new(Vec::new()));
        let transient_skips = Arc::new(AtomicU32::new(0));
        let defer_next = Arc::new(Mutex::new(None));
        let occluded_skips = Arc::new(AtomicU32::new(0));
        let present_gate = Arc::new(PresentGate::default());
        let acquires = Arc::new(AtomicU32::new(0));
        let id = WindowId::next();
        let (host_calls, host_call_sink) = HostCallCell::counting(id);
        let session_id = WindowSessionId::next();
        #[cfg(feature = "metrics")]
        let timings = Arc::new(crate::metrics::WindowTimings::new(
            session_id,
            config.period,
            crate::metrics::DEFAULT_FRAME_TIMINGS_CAPACITY,
        ));
        #[cfg(feature = "metrics")]
        let render_timings = RenderTimings::observing(Arc::clone(&timings));
        #[cfg(not(feature = "metrics"))]
        let render_timings = RenderTimings::default();
        let render_thread = RenderThread::spawn_holding(
            CountingPresenter {
                presented: Arc::clone(&presented),
                transient_skips: Arc::clone(&transient_skips),
                defer_next: Arc::clone(&defer_next),
                deferred: RenderDeferrals::default(),
                occluded_skips: Arc::clone(&occluded_skips),
                gate: Arc::clone(&present_gate),
                acquires: Arc::clone(&acquires),
            },
            id,
            Arc::clone(&config.wake),
            render_timings,
            first_frame_on_visible,
        );
        let first_present = render_thread.first_present_release();
        let config_size = config.size;
        let probe = Arc::new(LoopProbe::default());
        let os_activity = Arc::new(OsActivityCell::default());
        let mut task = WindowTask::from_parts(WindowTaskParts {
            session_id,
            host_calls: Arc::clone(&host_calls),
            render_thread,
            container,
            event_rx,
            wake: Arc::clone(&config.wake),
            link: config.link,
            clock: config.clock,
            period: config.period,
            command_tx: control.command_tx.clone(),
            size: config.size,
            latency_profile: LatencyProfile::default(),
            os_activity: Arc::clone(&os_activity),
            first_frame_on_visible,
            #[cfg(feature = "metrics")]
            timings,
        });
        task.hold_first_present(first_present.clone());
        task.attach_probe(Arc::clone(&probe), config.park_delay);
        #[cfg(feature = "devtools")]
        let devtools = task.open_devtools();
        let deaths = Arc::new(AtomicU32::new(0));
        let thread = UiThread {
            name: format!("kui-ui-{id:?}"),
            runtime: runtime.handle().clone(),
            on_exit,
            on_death: Some(Box::new({
                let deaths = Arc::clone(&deaths);
                move || {
                    deaths.fetch_add(1, Ordering::SeqCst);
                }
            })),
        }
        .spawn(task)
        .expect("spawn the loop's UI thread");
        Self {
            _runtime: runtime,
            events: Some(events),
            session_id,
            wake: config.wake,
            scheduler,
            host_calls,
            host_call_sink,
            probe,
            presented,
            transient_skips,
            defer_next,
            occluded_skips,
            present_gate,
            acquires,
            first_present_probe: first_present.clone(),
            first_present: FirstPresentHold::new(
                Some(first_present),
                crate::event::WindowGeometry::new(config_size, 1.0),
            ),
            thread: Some(thread),
            deaths,
            os_activity,
            _control: control,
            sent: Sent::default(),
            #[cfg(feature = "devtools")]
            devtools,
        }
    }

    /// Send a devtools command to the window task, as the debug socket
    /// does, and wait for its reply.
    #[cfg(feature = "devtools")]
    pub fn devtools(
        &self,
        command: crate::devtools::DevtoolsCommand,
    ) -> crate::devtools::DevtoolsResponse {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.devtools
            .send((command, reply))
            .expect("the window task serves devtools requests");
        response.blocking_recv().expect("a devtools reply")
    }

    /// Send a window event. `Occluded { occluded: false }` first releases
    /// the render thread's first present, as the host does on the main
    /// thread before it forwards the report.
    pub fn send(&mut self, event: WindowEvent) {
        self.host_side(&event);
        self.events
            .as_ref()
            .expect("window event channel open")
            .send(event)
            .expect("window event channel open");
        self.sent.events_processed += 1;
    }

    /// Send a window event and return the channel's own result, as the
    /// host's send sees it: `Closed` once the loop's receiver dropped,
    /// `Full` when the queue refuses it. Only an admitted event counts
    /// toward [`Self::settle`].
    ///
    /// # Errors
    ///
    /// The channel refused the event; it is returned inside the error.
    pub fn try_send(&mut self, event: WindowEvent) -> Result<(), TrySendError<WindowEvent>> {
        self.host_side(&event);
        let sent = self
            .events
            .as_ref()
            .expect("window event channel open")
            .send(event);
        if sent.is_ok() {
            self.sent.events_processed += 1;
        }
        sent
    }

    /// What the host does on the main thread for `event` before it forwards
    /// it (`AppHandler::handle_occluded`).
    fn host_side(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::Resized { geometry } | WindowEvent::ScaleFactorChanged { geometry } => {
                self.first_present.note_geometry(*geometry);
            }
            WindowEvent::Occluded { occluded } => {
                self.first_present.note_occluded(*occluded);
            }
            _ => {}
        }
    }

    /// The host takes the system's visible report but the window's queue
    /// loses it: the window task never learns the window is visible.
    pub fn lose_visible_report(&mut self) {
        self.host_side(&WindowEvent::Occluded { occluded: false });
    }

    /// The counter behind [`Self::acquires`], readable after
    /// [`Self::shutdown`].
    pub fn acquire_counter(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.acquires)
    }

    /// How often the render thread has waited for the window's first
    /// visibility report: once for a window started before it is visible
    /// ([`Self::start_before_visible`] on macOS), never for any other.
    pub fn first_present_waits(&self) -> u32 {
        self.first_present_probe.waits()
    }

    /// Wait up to `timeout` for the loop's UI thread to send its death
    /// notice, which it sends once, as its last act after an unwind.
    /// Polls every 1 ms; `false` when none came in time.
    pub fn wait_for_death(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            if self.deaths.load(Ordering::SeqCst) > 0 {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Publish Low Power and Reduce Motion and wake the loop (`EVENT`), as
    /// the host does after an OS notification changed them. The loop reads
    /// them at the top of the iteration that wake starts.
    pub fn set_os_activity(&self, low_power: bool, reduce_motion: bool) {
        self.store_os_activity(low_power, reduce_motion);
        self.wake.signal(WakeReason::EVENT);
    }

    /// Publish Low Power and Reduce Motion with no wake, as a host whose
    /// wake was lost would: the loop applies them at its next iteration,
    /// whatever wakes it.
    pub fn store_os_activity(&self, low_power: bool, reduce_motion: bool) {
        self.os_activity.store(OsActivity {
            low_power,
            reduce_motion,
        });
    }

    /// Store a learned latch reserve m on the window's wake slot with no
    /// wake, as its render thread does (L5): the loop applies it at its
    /// next iteration.
    pub fn store_latch_reserve(&self, reserve: Duration) {
        self.wake.note_latch_reserve(reserve);
    }

    /// The window's scheduler binding, for frame requests from outside the
    /// loop.
    pub fn scheduler(&self) -> &Arc<SchedulerBinding> {
        &self.scheduler
    }

    /// The window's session id: the key of its `metrics` hub
    /// (`kui::metrics::window_timings`) while the loop runs.
    pub const fn session_id(&self) -> WindowSessionId {
        self.session_id
    }

    /// The wakes the window's host-call cell sent its host: one per
    /// clean-to-dirty edge. The harness never takes on its own, so after a
    /// change this stays put until [`Self::take_host_calls`].
    pub fn host_call_wakes(&self) -> u32 {
        self.host_call_sink.wakes()
    }

    /// Take the host calls the loop wrote since the last take, as the host
    /// does: re-arm the cell, then take. The next change wakes the
    /// harness's host again.
    pub fn take_host_calls(&self) -> HostCalls {
        self.host_calls.take()
    }

    /// Skip the next `count` presents transiently, as a lost or outdated
    /// swap chain does. The render thread then asks the loop for a
    /// re-produce (`WakeReason::RETRY`).
    pub fn skip_presents(&self, count: u32) {
        self.transient_skips.store(count, Ordering::SeqCst);
    }

    /// Make the next submitted present defer render work that would draw
    /// `region`, as a renderer's `defer_render_work` does. Work that
    /// fits a later frame (`never_fits` false) makes the render thread
    /// signal `WakeReason::DEFERRED`; work that never fits is counted on the
    /// wake slot (`WakeSlot::deferrals_suppressed`).
    pub fn defer_next_render(&self, region: Rect, never_fits: bool) {
        *self.defer_next.lock() = Some((region, never_fits));
    }

    /// Skip the next `count` presents as occluded, as wgpu does for a window
    /// the system has not reported visible: it refuses the drawable. They
    /// are skipped after any [`Self::skip_presents`] still pending.
    pub fn skip_presents_occluded(&self, count: u32) {
        self.occluded_skips.store(count, Ordering::SeqCst);
    }

    /// Presents still to skip, transiently or as occluded: 0 once the
    /// render thread has skipped every one a test asked for.
    pub fn pending_skips(&self) -> u32 {
        self.transient_skips.load(Ordering::SeqCst) + self.occluded_skips.load(Ordering::SeqCst)
    }

    /// The drawables the render thread has requested so far: one per
    /// `PresentFrame::acquire`, which it calls for a checked frame whose
    /// composite changes the screen, before the present.
    pub fn acquires(&self) -> u32 {
        self.acquires.load(Ordering::SeqCst)
    }

    /// Stop the render thread inside its next present, until the returned
    /// hold is dropped: the frame it took stays unpresented, and a frame
    /// published meanwhile stays pending. This is what a descheduled render
    /// thread looks like to the loop and to a test.
    ///
    /// Holds count: the presents wait until every hold taken is dropped.
    /// [`Self::shutdown`] and [`Self::close`] join the render thread, so
    /// they let the presents through with holds still alive.
    pub fn hold_presents(&self) -> PresentHold {
        self.present_gate.hold();
        PresentHold(Arc::clone(&self.present_gate))
    }

    /// Deliver a link tick, as the link thread would.
    pub fn tick(&mut self, tick: LinkTick) {
        self.wake.tick(tick);
        self.sent.link_ticks += 1;
    }

    /// Fire an armed deadline, as the link thread would.
    pub fn fire_deadline(&mut self, at: Instant) {
        self.wake.deadline(at);
        self.sent.deadlines += 1;
    }

    /// Wait until the loop has handled everything sent and parked. Panics
    /// after `timeout`.
    pub fn settle(&self, timeout: Duration) -> ProbeState {
        let sent = self.sent;
        self.probe
            .wait_until(timeout, |state| {
                state.parked
                    && state.events_processed == sent.events_processed
                    && state.link_ticks == sent.link_ticks
                    && state.deadlines == sent.deadlines
            })
            .unwrap_or_else(|| {
                panic!(
                    "frame loop did not settle within {timeout:?}: {:?}",
                    self.probe.snapshot()
                )
            })
    }

    /// Wait until the loop has produced `count` steps. Panics after `timeout`.
    pub fn wait_for_frames(&self, count: usize, timeout: Duration) -> ProbeState {
        self.probe
            .wait_until(timeout, |state| state.frames.len() >= count)
            .unwrap_or_else(|| panic!("fewer than {count} frames within {timeout:?}"))
    }

    /// Wait until `done` holds. Panics after `timeout`.
    pub fn wait_until(&self, timeout: Duration, done: impl Fn(&ProbeState) -> bool) -> ProbeState {
        self.probe.wait_until(timeout, done).unwrap_or_else(|| {
            panic!(
                "the frame loop's report did not reach the condition within {timeout:?}: {:?}",
                self.probe.snapshot()
            )
        })
    }

    /// A copy of the loop's report.
    pub fn probe(&self) -> ProbeState {
        self.probe.snapshot()
    }

    /// Run `hook` on the loop's thread at its next park
    /// ([`LoopProbe::on_next_park`]).
    pub fn on_next_park(&self, hook: impl FnOnce() + Send + 'static) {
        self.probe.on_next_park(hook);
    }

    /// Run `hook` on the loop's thread just after its next clock sample
    /// ([`LoopProbe::on_next_iteration`]).
    pub fn on_next_iteration(&self, hook: impl FnOnce() + Send + 'static) {
        self.probe.on_next_iteration(hook);
    }

    /// Frames the presenter received once `done` holds, polled up to
    /// `timeout` (the render thread is asynchronous).
    pub fn presented_until(
        &self,
        timeout: Duration,
        done: impl Fn(&[PresentedFrame]) -> bool,
    ) -> Vec<PresentedFrame> {
        let end = Instant::now() + timeout;
        loop {
            let frames = self.presented.lock().clone();
            if done(&frames) || Instant::now() >= end {
                return frames;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait until the render thread has caught up with the loop, and return
    /// the frames the presenter has received by then: the newest frame the
    /// loop published is among them, and the render thread has stored
    /// presented feedback for each ([`Self::feedback_stored`]).
    ///
    /// A baseline count of presented frames is taken here. The render
    /// thread presents on its own schedule, so the loop's newest
    /// publication may still be on its way when the loop has parked.
    /// Counted before it arrives, that frame shows up after the baseline,
    /// as one more than the test then expects (review PF-21).
    ///
    /// The caller keeps the loop from publishing meanwhile: a parked loop,
    /// under a clock the test holds. Panics after `timeout`, which is also
    /// what happens when the newest published frame is one the presenter
    /// skipped ([`Self::skip_presents`]): it never arrives.
    pub fn presented_through_published(&self, timeout: Duration) -> Vec<PresentedFrame> {
        let end = Instant::now() + timeout;
        loop {
            let published = self.probe.published_through();
            let frames = self.presented.lock().clone();
            let newest = frames.last().map(|frame| frame.frame_id);
            let arrived = published.is_none_or(|id| newest.is_some_and(|newest| newest >= id));
            let stored = self.wake.presented_stores();
            if arrived && stored >= frames.len() as u64 {
                return frames;
            }
            assert!(
                Instant::now() < end,
                "the render thread did not catch up with the loop within {timeout:?}: the loop \
                 published through frame {published:?}, the presenter received {} frames, the \
                 newest {newest:?}, and presented feedback was stored {stored} times",
                frames.len()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait until the render thread has stored presented feedback for every
    /// frame the presenter has received. It stores after the present
    /// returns, so a frame is in [`Self::presented_until`] first. Panics
    /// after `timeout`.
    pub fn feedback_stored(&self, timeout: Duration) {
        let end = Instant::now() + timeout;
        loop {
            let presented = self.presented.lock().len() as u64;
            let stored = self.wake.presented_stores();
            if stored >= presented {
                return;
            }
            assert!(
                Instant::now() < end,
                "the render thread stored presented feedback for {stored} of {presented} \
                 presented frames within {timeout:?}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Stop the loop (`SHUTDOWN`, as app exit does) and join its UI thread;
    /// the render thread joins inside. The thread sent no death notice.
    pub fn shutdown(mut self) {
        self.present_gate.open();
        let thread = self.thread.take().expect("the loop's UI thread");
        thread.request_shutdown();
        assert_eq!(
            thread.join_within(JOIN_TIMEOUT),
            UiThreadExit::Returned,
            "the loop ended at SHUTDOWN"
        );
        self.assert_deaths(0);
    }

    /// Join a loop intentionally made to panic by a test, including
    /// teardown. The thread sent exactly one death notice.
    pub fn join_panicked(mut self) {
        // The unwinding loop joins the render thread: a held present would
        // keep it waiting.
        self.present_gate.open();
        let thread = self.thread.take().expect("the loop's UI thread");
        assert_eq!(
            thread.join_within(JOIN_TIMEOUT),
            UiThreadExit::Panicked,
            "the loop panicked"
        );
        self.assert_deaths(1);
    }

    /// After the join: the notice runs on the UI thread before it ends, so
    /// the count is final.
    fn assert_deaths(&self, expected: u32) {
        assert_eq!(
            self.deaths.load(Ordering::SeqCst),
            expected,
            "death notices the loop's UI thread sent"
        );
    }

    /// Drop the window's event sender, as the main thread does when the
    /// window closes, without joining the loop. [`Self::close`] joins it.
    pub fn close_channel(&mut self) {
        self.events = None;
    }

    /// Close the window's event channel, as the main thread does when the
    /// window closes, and join the loop without signalling `SHUTDOWN`. The
    /// thread sent no death notice.
    pub fn close(mut self) {
        self.close_channel();
        self.present_gate.open();
        let thread = self.thread.take().expect("the loop's UI thread");
        assert_eq!(
            thread.join_within(JOIN_TIMEOUT),
            UiThreadExit::Returned,
            "the loop ended on its disconnected channel"
        );
        self.assert_deaths(0);
    }
}

impl Drop for LoopHarness {
    fn drop(&mut self) {
        // The loop joins the render thread when it ends: a present still
        // held would keep both waiting.
        self.present_gate.open();
        if let Some(thread) = self.thread.take() {
            thread.request_shutdown();
            // Joined (or detached) before the runtime the thread entered
            // drops with the fields.
            let _ = thread.join_within(JOIN_TIMEOUT);
        }
    }
}

/// Where the counting presenter waits while a test holds it
/// ([`LoopHarness::hold_presents`]).
///
/// Each hold counts, and a present waits until every hold is released, so
/// dropping one of two holds keeps the presents stopped. Teardown opens the
/// gate for good: it joins the render thread, which a held present would
/// keep waiting.
#[derive(Default)]
struct PresentGate {
    state: Mutex<GateState>,
    released: Condvar,
}

/// The holds a [`PresentGate`] counts, and whether teardown opened it.
#[derive(Default)]
struct GateState {
    holds: u32,
    open: bool,
}

impl PresentGate {
    /// Stop the presents until this hold, and every other, is released.
    fn hold(&self) {
        self.state.lock().holds += 1;
    }

    /// Release one hold, and let the presents through once none is left.
    fn release(&self) {
        let mut state = self.state.lock();
        state.holds = state.holds.saturating_sub(1);
        if state.holds == 0 {
            self.released.notify_all();
        }
    }

    /// Let every present through from now on, held or not.
    fn open(&self) {
        self.state.lock().open = true;
        self.released.notify_all();
    }

    /// Return once no test holds the presenter, or teardown opened it.
    fn pass(&self) {
        let mut state = self.state.lock();
        while state.holds > 0 && !state.open {
            self.released.wait(&mut state);
        }
    }
}

/// Keeps the harness's render thread inside a present until dropped
/// ([`LoopHarness::hold_presents`]).
#[must_use = "dropping the hold lets the presents through"]
pub struct PresentHold(Arc<PresentGate>);

impl Drop for PresentHold {
    fn drop(&mut self) {
        self.0.release();
    }
}

struct CountingPresenter {
    presented: Arc<Mutex<Vec<PresentedFrame>>>,
    /// Presents still to skip transiently ([`LoopHarness::skip_presents`]).
    transient_skips: Arc<AtomicU32>,
    /// Presents still to skip as occluded
    /// ([`LoopHarness::skip_presents_occluded`]).
    occluded_skips: Arc<AtomicU32>,
    /// Where a present waits while a test holds the presenter.
    gate: Arc<PresentGate>,
    /// Counts `acquire` calls ([`LoopHarness::acquires`]).
    acquires: Arc<AtomicU32>,
    /// Render work the next submitted present defers, and whether it never
    /// fits ([`LoopHarness::defer_next_render`]).
    defer_next: Arc<Mutex<Option<(Rect, bool)>>>,
    /// What the last submitted present deferred, until the render thread
    /// takes it.
    deferred: RenderDeferrals,
}

impl PresentFrame for CountingPresenter {
    fn acquire(&mut self) {
        self.acquires.fetch_add(1, Ordering::SeqCst);
    }

    fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
        self.gate.pass();
        let take = |left: &AtomicU32| {
            left.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        };
        if take(&self.transient_skips) {
            return SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceLost);
        }
        if take(&self.occluded_skips) {
            return SurfaceFrameOutcome::skipped(SlotOutcome::Occluded);
        }
        self.presented.lock().push(PresentedFrame {
            frame_id: snapshot.frame_id,
            viewport: snapshot.viewport,
            render_budget: snapshot.render_budget,
            target: snapshot.target,
            native_period: snapshot.native_period,
            background: snapshot.background,
            force_full_damage: snapshot.force_full_damage,
        });
        let defer = self.defer_next.lock().take();
        if let Some((region, never_fits)) = defer {
            self.deferred.defer(region, never_fits);
        }
        // A present-return instant, as `Queue::present` gives the
        // compositor: without one the render thread reports no presented
        // feedback, and the loop tests could not see what that feedback
        // costs the window task.
        SurfaceFrameOutcome::submitted_at(Instant::now())
    }

    fn take_render_deferrals(&mut self) -> RenderDeferrals {
        std::mem::take(&mut self.deferred)
    }
}
