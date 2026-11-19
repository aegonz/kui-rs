//! The window's frame loop, run on the window's UI thread.
//!
//! This module provides [`WindowTask`], which runs on a `std::thread` of its
//! own (`app::ui_thread`, MOD-01) and owns the component tree, layout,
//! input, and primitive recording for a window. It does *not* own the GPU
//! surface: that lives on a dedicated per-window render thread (see
//! [`render_thread`](super::render_thread)). The main winit thread stays
//! free for event routing only.
//!
//! # Architecture (KUI v2 V2)
//!
//! ```text
//! link thread ──tick/deadline──┐        render thread ──RETRY───────┐
//! scheduler binding ──edges────┼──▶ WakeSlot (bits + parker) ◀──────┘
//!                              │    WakeSlot (stored, no wake) ◀── render
//!                              │      thread: render cost, GPU cost sample,
//!                              │      presented feedback
//! event channel, devtools, host exit ──EVENT/DEVTOOLS/SHUTDOWN──▶ WakeSlot
//! WindowTask::run, per iteration:
//!   now = clock.now()                       (the one clock sample)
//!   events + wake bits + stored presented feedback
//!             → FrameScheduler::observe(..)
//!   registry: pending lanes (content demand) and next_registration_wake
//!             → FrameScheduler::observe(..)
//!   step(now): Produce → FrameStep::run → loop
//!              WaitUntil(t) → link.arm_deadline(t, or an owed retry's
//!                             earlier due instant) → wait
//!              Idle → link.arm_deadline(an owed retry's due instant),
//!                     else link.disarm_deadline() if armed → wait
//! ```
//!
//! - Rendering happens at the top of the loop when a slot is due, so the loop
//!   never parks with a due frame (HOST-15).
//! - No tokio timer on the frame path: deadlines fire from the link thread.
//! - One frame per link slot; clean steps publish nothing; the link stops
//!   after 2 idle slots, and idle windows render nothing. An idle loop
//!   disarms the deadline it armed, so no stale deadline wakes it.
//! - The loop parks on the wake slot with `std::thread::park`; it never
//!   awaits, so a tokio worker never hosts it (`render_cadence_gate`).
//!
//! # Thread Safety
//!
//! All wgpu operations are thread-safe (Device and Queue are Send + Sync).
//! The `WindowSurface` must be created on the main thread (macOS requirement)
//! but is then moved once — into the render thread at window startup. The
//! [`FrameSnapshot`][crate::render::FrameSnapshot] handed across the mailbox
//! is owned and `Send`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::link_thread::{LinkControl, LinkThread};
use kui_frame::{
    ActivityState, Clock, ControlFlow, Decision, FrameDemand, FrameScheduler, GpuTerm, JoinedCosts,
    LATCH_RESERVE, Lane, LinkSink, Produce, SchedulerConfig, SchedulerEvent, StageCostJoin,
    TickArrival, VsyncSource,
};

use crate::component::{EventTimestamp, InputEvent};
use crate::damage::FullDamageReason;
use crate::event::{
    AppCommandTx, CoalescedWindowEventDrain, TryRecvError, WindowEvent, WindowEventRx,
};
use crate::graphics::{Compositor, GpuCostSample, WindowSurface};
use crate::layout::Size;
use crate::metrics::metrics;
use crate::platform::{OsActivity, OsActivityCell};
use crate::text::{DefaultFontFamily, TextMeasurer};
use crate::view_host::ViewContainer;
use crate::window::{LatencyProfile, WindowId, WindowSessionId};

use super::frame_step::{FramePublisher, FrameStep, FrameStepParts, StepOutcome};
use super::host_calls::HostCallCell;
use super::render_thread::{RenderThread, RenderTimings};
use super::wake::{WakeReason, WakeSlot};
use super::window_activity::os_flags_after;

/// Configuration for creating a [`WindowTask`].
///
/// Groups all the parameters needed to create a window task,
/// making the API cleaner and more maintainable.
pub struct WindowTaskConfig {
    /// The window's unique identifier.
    pub id: WindowId,
    /// The app-facing session id.
    pub session_id: WindowSessionId,
    /// The window's host-call cell: the frame step writes cursor,
    /// pointer-grab and IME calls into it, and the host makes them.
    pub host_calls: Arc<HostCallCell>,
    /// GPU surface (created on main thread, ownership transferred).
    pub surface: WindowSurface,
    /// View container with the view factory.
    pub container: ViewContainer,
    /// Receiver for events from main thread.
    pub event_rx: WindowEventRx,
    /// The window's wake slot: the scheduler binding, the render thread and
    /// the link thread signal it.
    pub wake: Arc<WakeSlot>,
    /// The window's vsync source. `WindowTask::new` registers it with the
    /// process link thread.
    pub vsync: Box<dyn VsyncSource>,
    /// The frame loop's clock (production: `kui_frame::SystemClock`).
    pub clock: Arc<dyn Clock>,
    /// The display refresh period at creation; the frame scheduler owns it
    /// from here (`FrameIntervalChanged` → `SchedulerEvent::Period`).
    pub period: Duration,
    /// Sender for main-thread commands.
    pub command_tx: AppCommandTx,
    /// Initial window size.
    pub size: Size,
    /// Default font family for all text.
    pub default_font_family: Option<String>,
    /// Latency/event-drain policy for this window.
    pub latency_profile: LatencyProfile,
    /// The host's OS activity flags (Low Power, Reduce Motion; V1-D17),
    /// which the loop reads at the top of every iteration (DLH-i). The host
    /// signals `EVENT` after it publishes a change.
    pub os_activity: Arc<OsActivityCell>,
    /// Shared live GPU handles for the UI-thread offscreen screenshotter
    /// (devtools `Screenshot` command). The render thread owns the on-screen
    /// surface; this carries cloned `Arc<Device>` / `Arc<Queue>` /
    /// `Arc<Mutex<TextSystem>>` plus a shallow `ShaderRegistry` clone so the
    /// window task can build a second `UnifiedRenderer` and read frames back
    /// without touching the render thread. `None` only if the app declines to
    /// supply them (it always supplies them today).
    #[cfg(feature = "devtools")]
    pub screenshot_gpu: Option<crate::devtools::ScreenshotGpu>,
}

/// Whether a new window's first present waits for the system's visibility
/// report (`WindowTaskParts::first_frame_on_visible`).
/// The host's windows and the `testing` harness's new windows both read it.
pub(crate) const NEW_WINDOW_FIRST_FRAME_ON_VISIBLE: bool =
    new_window_first_frame_on_visible(cfg!(target_os = "macos"));

/// The rule behind [`NEW_WINDOW_FIRST_FRAME_ON_VISIBLE`], for a target that is
/// macOS or not.
///
/// On macOS wgpu refuses a drawable until the system reports the window
/// visible, and winit relays the report. Elsewhere wgpu does not refuse,
/// and winit may never send it (Windows, Wayland): a window that waited
/// would never draw.
const fn new_window_first_frame_on_visible(macos: bool) -> bool {
    macos
}

/// What `WindowTask::from_parts` assembles: everything `new` builds from the
/// winit window and the GPU surface, so the `testing` harness can supply its
/// own host, presenter, clock and link.
pub(crate) struct WindowTaskParts {
    pub session_id: WindowSessionId,
    pub host_calls: Arc<HostCallCell>,
    pub render_thread: RenderThread,
    pub container: ViewContainer,
    pub event_rx: WindowEventRx,
    pub wake: Arc<WakeSlot>,
    pub link: Box<dyn LinkControl>,
    pub clock: Arc<dyn Clock>,
    pub period: Duration,
    pub command_tx: AppCommandTx,
    pub size: Size,
    pub latency_profile: LatencyProfile,
    pub os_activity: Arc<OsActivityCell>,
    /// A new window not yet reported visible: its render thread was spawned
    /// holding its first present, which the host releases on the system's
    /// first visibility report. The task builds and publishes its first
    /// frame at once, and builds on demand for at most
    /// [`FIRST_FRAME_FLAT_RETRY`] while it waits; past that, with no report,
    /// it treats the window as occluded.
    pub first_frame_on_visible: bool,
    #[cfg(feature = "metrics")]
    pub timings: Arc<crate::metrics::WindowTimings>,
}

/// The frame loop of one window.
///
/// Each window gets its own `WindowTask`, run on the window's UI thread.
/// Events are processed immediately to update state; each frame's primitives
/// are recorded into an owned [`FrameSnapshot`][crate::render::FrameSnapshot]
/// and published to the window's render thread, which presents at vsync. The
/// UI thread never blocks on the GPU.
///
/// # Ownership
///
/// The task owns a [`FrameStep`], which owns:
/// - [`RenderThread`]: the producer handle to the render thread (which owns
///   the GPU `WindowSurface`, swap chain, renderer, and damage state).
/// - `ViewContainer`: component tree, reconciler, overlay manager.
///
/// # Lifecycle
///
/// 1. Created by main thread during `create_window()`.
/// 2. `WindowSurface` created on main thread (macOS requirement).
/// 3. The surface is wrapped in a `Compositor` and moved onto the render
///    thread in `WindowTask::new`, and the window's vsync source is
///    registered with the process link thread; the task then moves to the
///    window's UI thread (`UiThread::spawn`).
/// 4. The loop runs until the event channel disconnects or the host signals
///    `SHUTDOWN`.
/// 5. On every exit, including an unwind, the container drops
///    and unmounts its elements before a final drop guard drains every
///    callback, including those registered by unmount hooks. The render
///    thread shuts down and joins when the task's frame step drops.
pub struct WindowTask {
    /// One production step: container, render thread and staged frame state.
    step: FrameStep,

    /// Receiver for events from the main thread.
    event_rx: WindowEventRx,

    /// The window's wake slot: the scheduler binding, the render thread and
    /// the link thread signal it.
    wake: Arc<WakeSlot>,

    /// The window's link (production: a `LinkHandle` on the process link
    /// thread).
    link: Box<dyn LinkControl>,
    /// Whether the loop last started the link.
    link_running: bool,
    /// The deadline armed on the link, if any, until its own `DEADLINE`
    /// wake (matched by instant) or `disarm`.
    armed: Option<Instant>,
    /// Paces the re-produce a transient present failure owes (H-3).
    retry: RetryBackoff,
    /// Whether the render thread has presented a frame of this window.
    /// Until it has, a failed present is retried every native period
    /// (`RetryBackoff::fail_first_frame`).
    presented: bool,
    /// While a new window waits for its first visibility report: the
    /// instant after which, with no report, the task treats the window as
    /// occluded. `None` once the report came, the window was reported
    /// occluded, or the instant passed, and for a window that never waited.
    first_frame_by: Option<Instant>,
    /// The handle that releases the render thread's first present, until
    /// this task releases it: on the first visibility report, or after it
    /// publishes the frame a geometry change before the report asked for.
    /// The host holds a clone (`first_present_release`).
    first_present: Option<super::render_thread::FirstPresentRelease>,
    /// The window was reported visible with geometry still to build: the
    /// next produce releases the first present once it has run.
    release_after_produce: bool,
    /// When to produce: one frame per slot, the input rule, idle stop.
    scheduler: FrameScheduler,
    /// The late latch's per-frame join: each published frame's u, r
    /// and g, fed to the scheduler's estimator once all three are in.
    cost_join: StageCostJoin,
    /// The loop's clock; `run` samples it once per iteration.
    clock: Arc<dyn Clock>,
    /// Key window, occlusion, Low Power and Reduce Motion.
    activity: ActivityState,
    /// The host's OS activity flags, read at the top of every iteration
    /// (DLH-i).
    os_activity: Arc<OsActivityCell>,
    /// The OS flags the loop last applied to `activity`.
    os_seen: OsActivity,
    #[cfg(feature = "testing")]
    probe: Option<Arc<super::testing::LoopProbe>>,
    #[cfg(feature = "testing")]
    park_delay: Duration,
    /// Demand was noted since the last `Produce`. With `metrics`, a wait
    /// without it releases link-slot demand; with `testing`, a wait with it
    /// and no wake armed is the HOST-15 shape.
    #[cfg(any(feature = "metrics", feature = "testing"))]
    demand_pending: bool,

    /// Latency/event-drain policy for this window.
    latency_profile: LatencyProfile,

    /// Keeps this window's FrameTimings discoverable through
    /// `kui::metrics::window_timings` for the window's lifetime. Dropping it
    /// unregisters the window. The render thread holds its own `Arc`.
    #[cfg(feature = "metrics")]
    _timings_registration: crate::metrics::WindowTimingsRegistration,
    /// This window's FrameTimings hub (ring, link-slot accountant,
    /// input-latency histograms), shared with the render thread.
    #[cfg(feature = "metrics")]
    timings: Arc<crate::metrics::WindowTimings>,
    /// The instant of the last `WaitUntil` the loop waited for, until the
    /// next `Produce` or `Idle` (A9's `WaitedForLatch`).
    #[cfg(feature = "metrics")]
    waited_until: Option<Instant>,
    /// The planned start the armed deadline waits for: the deadline and
    /// what the scheduler waits for there. `None` for a retry's deadline,
    /// a registration's wait or no wait.
    #[cfg(feature = "metrics")]
    planned: Option<(Instant, kui_frame::WaitCause)>,
    /// What this iteration's take found that can start a planned frame:
    /// the armed deadline it took, fired by the clock sample, and the V(k)
    /// of a tick it took as a parked wake.
    #[cfg(feature = "metrics")]
    took: TookForStart,

    /// Devtools requests from the debug socket server, opened by
    /// [`Self::open_devtools`]; `None` until the event loop wires a window
    /// up. Each request executes against the live [`ViewContainer`] and
    /// replies on its bundled `oneshot`. Every send signals `DEVTOOLS`.
    #[cfg(feature = "devtools")]
    devtools_rx: Option<crate::devtools::DevtoolsRequestRx>,

    /// Shared live GPU handles for the offscreen screenshotter, stored from
    /// the config. `Some` once the app wired them up (always, today). Held so
    /// the [`Screenshotter`][crate::devtools::Screenshotter] can be built
    /// lazily on the first `Screenshot` command.
    #[cfg(feature = "devtools")]
    screenshot_gpu: Option<crate::devtools::ScreenshotGpu>,

    /// The UI-thread offscreen renderer, built lazily from `screenshot_gpu` on
    /// the first `Screenshot` command (so windows that never screenshot pay
    /// nothing for pipeline compilation). `None` until then.
    #[cfg(feature = "devtools")]
    screenshotter: Option<crate::devtools::Screenshotter>,

    /// The late latch's GPU cost source, from `KUI_GPU_COST` (G-time).
    #[cfg(feature = "devtools")]
    gpu_cost_source: crate::devtools::GpuCostSource,

    /// The last event batch's storage, handed back to the next batch so a
    /// batch allocates nothing once it has grown to the drain budget
    /// (`LatencyProfile::max_events_per_frame`, H-5).
    event_batch: Vec<WindowEvent>,

    /// Must remain the last field: Rust drops fields in declaration order,
    /// so every container unmount runs before the final registry drain.
    /// This also covers an unwind, and a task dropped before it ran (a UI
    /// thread that failed to spawn).
    _registry_shutdown: RegistryShutdownGuard,
}

/// Owns the binding until every other window-task field has dropped.
pub(super) struct RegistryShutdownGuard(pub(super) Arc<crate::scheduler::SchedulerBinding>);

impl Drop for RegistryShutdownGuard {
    fn drop(&mut self) {
        // No caller locks are held, and the container has already unmounted.
        self.0.shutdown();
    }
}

/// The scheduler a window runs, active and with its initial geometry
/// pending, so the first iteration produces the first frame. The window
/// task and the headless loop (`testing`) build theirs here.
/// What the loop knew at an iteration's clock sample: whether it had
/// parked, and the wake reasons already pending then.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(feature = "metrics"), allow(dead_code))]
struct LoopSample {
    parked: bool,
    at_sample: WakeReason,
}

/// What an iteration's take found that can start a planned frame
/// ([`WindowTask::note_frame_start`]).
#[derive(Clone, Copy, Debug, Default)]
#[cfg(feature = "metrics")]
struct TookForStart {
    /// The armed deadline, taken by a parked wake that had it by the clock
    /// sample.
    deadline: Option<Instant>,
    /// The V(k) of a tick taken by a parked wake.
    tick: Option<Instant>,
    /// The iteration handled window events.
    events: bool,
}

impl LoopSample {
    /// How the loop took a tick it takes this iteration.
    #[cfg(feature = "metrics")]
    fn tick_taken(self) -> kui_frame::TickTaken {
        if !self.at_sample.contains(WakeReason::LINK) {
            kui_frame::TickTaken::AfterSample
        } else if self.parked {
            kui_frame::TickTaken::Parked
        } else {
            kui_frame::TickTaken::Busy
        }
    }
}

pub(super) fn window_scheduler(period: Duration, tick_arrival: TickArrival) -> FrameScheduler {
    let mut scheduler = FrameScheduler::new(SchedulerConfig {
        period,
        idle_slots_before_stop: 2,
        latch_reserve: LATCH_RESERVE,
    });
    // A CVDisplayLink's ticks arrive 0.50 to 0.74 T after their vsync,
    // so its window starts each slot at its vsync instead of waiting a
    // quarter period for a tick that cannot come in time.
    scheduler.set_tick_arrival(tick_arrival);
    scheduler.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
    scheduler.observe(SchedulerEvent::Geometry);
    scheduler
}

/// Install what every window's environment carries: the text measurer the
/// window shapes with, and the app's default font family. A window and the
/// headless loop share it (QA-07).
pub(super) fn install_window_environment(
    container: &mut ViewContainer,
    text_measurer: Option<TextMeasurer>,
    default_font_family: Option<String>,
) {
    if let Some(text_measurer) = text_measurer {
        container.environment_mut().insert(text_measurer);
    }
    if let Some(family) = default_font_family {
        container
            .environment_mut()
            .insert(DefaultFontFamily::new(family));
    }
}

#[cfg(feature = "devtools")]
#[derive(Clone, Copy)]
enum DevtoolsCursorAction<'a> {
    Move(&'a crate::devtools::Target),
    Flash(&'a crate::devtools::Target),
}

#[cfg(feature = "devtools")]
fn devtools_cursor_action(
    command: &crate::devtools::DevtoolsCommand,
) -> Option<DevtoolsCursorAction<'_>> {
    use crate::devtools::DevtoolsCommand;

    match command {
        DevtoolsCommand::Click { target } | DevtoolsCommand::PointerDown { target } => {
            Some(DevtoolsCursorAction::Flash(target))
        }
        DevtoolsCommand::Hover { target }
        | DevtoolsCommand::PointerMove { target }
        | DevtoolsCommand::PointerUp { target }
        | DevtoolsCommand::Drag { to: target, .. } => Some(DevtoolsCursorAction::Move(target)),
        _ => None,
    }
}

impl WindowTask {
    /// Creates a new window task from configuration.
    pub fn new(config: WindowTaskConfig) -> Self {
        #[cfg(feature = "devtools")]
        let screenshot_gpu = config.screenshot_gpu;
        let WindowTaskConfig {
            id,
            session_id,
            host_calls,
            surface,
            mut container,
            event_rx,
            wake,
            vsync,
            clock,
            period,
            command_tx,
            size,
            default_font_family,
            latency_profile,
            os_activity,
            ..
        } = config;
        // Inject the TextMeasurer into the environment for text layout, and
        // the default font family if set.
        let text_measurer = surface.text_measurer();
        install_window_environment(
            &mut container,
            Some(text_measurer.clone()),
            default_font_family,
        );
        let compositor = Compositor::new(surface, size, text_measurer);
        #[cfg(feature = "metrics")]
        let timings = Arc::new(crate::metrics::WindowTimings::new(
            session_id,
            period,
            crate::metrics::DEFAULT_FRAME_TIMINGS_CAPACITY,
        ));
        #[cfg(feature = "metrics")]
        let render_timings = RenderTimings::observing(Arc::clone(&timings));
        #[cfg(not(feature = "metrics"))]
        let render_timings = RenderTimings::default();
        // Move the compositor to its dedicated render thread: the single
        // hand-off across the thread boundary. The render thread signals the
        // wake slot with `RETRY` after a transiently skipped present, so the
        // retry frame always has demand (audit C4+C6).
        let render_thread = RenderThread::spawn(
            compositor,
            id,
            Arc::clone(&wake),
            render_timings,
            NEW_WINDOW_FIRST_FRAME_ON_VISIBLE,
        );
        let first_present = render_thread.first_present_release();
        let sink: Arc<dyn LinkSink> = Arc::clone(&wake) as Arc<dyn LinkSink>;
        let link = Box::new(LinkThread::global().register(vsync, sink));
        #[cfg_attr(not(feature = "devtools"), allow(unused_mut))]
        let mut task = Self::from_parts(WindowTaskParts {
            session_id,
            host_calls,
            render_thread,
            container,
            event_rx,
            wake,
            link,
            clock,
            period,
            command_tx,
            size,
            latency_profile,
            os_activity,
            first_frame_on_visible: NEW_WINDOW_FIRST_FRAME_ON_VISIBLE,
            #[cfg(feature = "metrics")]
            timings,
        });
        #[cfg(feature = "devtools")]
        {
            task.screenshot_gpu = screenshot_gpu;
        }
        task.hold_first_present(first_present);
        task
    }

    /// Give the task its own handle on the render thread's first-present
    /// hold (a task built with `first_frame_on_visible`).
    pub(crate) fn hold_first_present(
        &mut self,
        release: super::render_thread::FirstPresentRelease,
    ) {
        self.first_present = Some(release);
    }

    /// The handle the host calls when the system reports the window visible,
    /// which lets the render thread present the frame already built. The
    /// host takes a clone before the task moves to its UI thread; the task
    /// keeps its own for the geometry case and for a stale held frame.
    pub(crate) fn first_present_release(
        &self,
    ) -> Option<super::render_thread::FirstPresentRelease> {
        self.first_present.clone()
    }

    /// The window's timings, for the host's show and visibility stamps.
    #[cfg(feature = "metrics")]
    pub(crate) fn timings(&self) -> Arc<crate::metrics::WindowTimings> {
        Arc::clone(&self.timings)
    }

    /// The task stopped waiting for the first visibility report: the frame
    /// the render thread holds is stale by the time the window is shown.
    fn held_frame_stale(&self) {
        if let Some(release) = &self.first_present {
            release.held_frame_stale();
        }
    }

    /// Assemble a window task. The scheduler starts with the window active
    /// and the initial geometry pending, so the first iteration produces the
    /// first frame, also for a window not yet reported visible: its render
    /// thread holds the drawable, not the build.
    pub(crate) fn from_parts(parts: WindowTaskParts) -> Self {
        let tick_arrival = parts.link.tick_arrival();
        let scheduler = window_scheduler(parts.period, tick_arrival);
        let activity = ActivityState::ACTIVE;
        // wgpu refuses a drawable until the system reports the window
        // visible, about 12.5 ms after an opaque window is shown (measured),
        // and a window's first frame costs about 24 ms of CPU. The frame is
        // built during that wait; the render thread presents it on the
        // report. One clock read per window.
        let first_frame_by = parts.first_frame_on_visible.then(|| {
            let now = parts.clock.now();
            // The T3 fail-fast reads it: a window never reported visible
            // fails fast instead of running with no frame on screen.
            #[cfg(feature = "metrics")]
            parts.timings.note_occluded(now, true);
            now + FIRST_FRAME_FLAT_RETRY
        });
        let registry_shutdown = RegistryShutdownGuard(Arc::clone(parts.container.scheduler()));
        let mut step = FrameStep::new(FrameStepParts {
            session_id: parts.session_id,
            host_calls: parts.host_calls,
            publisher: FramePublisher::Render(parts.render_thread),
            container: parts.container,
            command_tx: parts.command_tx,
            size: parts.size,
            clock: Arc::clone(&parts.clock),
            #[cfg(feature = "metrics")]
            timings: Arc::clone(&parts.timings),
        });
        step.set_activity(activity);
        #[cfg(feature = "metrics")]
        step.set_link_tick_arrival(tick_arrival);
        Self {
            step,
            event_rx: parts.event_rx,
            wake: parts.wake,
            link: parts.link,
            link_running: false,
            armed: None,
            retry: RetryBackoff::default(),
            presented: false,
            first_frame_by,
            first_present: None,
            release_after_produce: false,
            scheduler,
            cost_join: StageCostJoin::new(),
            clock: parts.clock,
            activity,
            os_activity: parts.os_activity,
            os_seen: OsActivity::default(),
            latency_profile: parts.latency_profile,
            #[cfg(feature = "metrics")]
            _timings_registration: crate::metrics::register_window_timings(&parts.timings),
            #[cfg(feature = "metrics")]
            timings: parts.timings,
            #[cfg(feature = "metrics")]
            waited_until: None,
            #[cfg(feature = "metrics")]
            planned: None,
            #[cfg(feature = "metrics")]
            took: TookForStart::default(),
            #[cfg(feature = "devtools")]
            devtools_rx: None,
            #[cfg(feature = "devtools")]
            screenshot_gpu: None,
            #[cfg(feature = "devtools")]
            screenshotter: None,
            #[cfg(feature = "devtools")]
            gpu_cost_source: crate::devtools::GpuCostSource::from_env(),
            #[cfg(feature = "testing")]
            probe: None,
            #[cfg(feature = "testing")]
            park_delay: Duration::ZERO,
            #[cfg(any(feature = "metrics", feature = "testing"))]
            demand_pending: false,
            event_batch: Vec::new(),
            _registry_shutdown: registry_shutdown,
        }
    }

    /// Report to `probe` and delay each park by `park_delay` (`testing`).
    #[cfg(feature = "testing")]
    pub(crate) fn attach_probe(
        &mut self,
        probe: Arc<super::testing::LoopProbe>,
        park_delay: Duration,
    ) {
        self.probe = Some(probe);
        self.park_delay = park_delay;
    }

    /// Open this window's devtools request channel and return the sender the
    /// debug socket server holds. Each request wakes the loop (`DEVTOOLS`).
    #[cfg(feature = "devtools")]
    pub(crate) fn open_devtools(&mut self) -> crate::devtools::DevtoolsRequestTx {
        let (tx, rx) = crate::devtools::request_channel(Arc::clone(&self.wake));
        self.devtools_rx = Some(rx);
        tx
    }

    /// The window's wake slot. The UI thread's handle signals `SHUTDOWN` on
    /// it.
    pub(crate) const fn wake(&self) -> &Arc<WakeSlot> {
        &self.wake
    }

    /// Record whether the window's UI thread set user-interactive QoS
    /// (DLH-j): the first thing the thread does with its task.
    #[cfg(feature = "metrics")]
    pub(crate) fn note_ui_thread_qos(&self, set: bool) {
        self.timings.note_qos(set);
    }

    /// Execute one devtools request against the live container and reply on
    /// its bundled `oneshot`.
    #[cfg(feature = "devtools")]
    fn handle_devtools_request(&mut self, request: crate::devtools::DevtoolsRequest) {
        use crate::devtools::{DevtoolsCommand, DevtoolsResponse};

        let (command, reply) = request;
        let response = match &command {
            // Screenshot renders on the UI thread via a second
            // `UnifiedRenderer` that shares the live device/queue/text
            // system — `execute` returns "unimplemented" for it. Handled
            // here because it needs the window task's GPU handles, size,
            // and scale factor, none of which the container-only executor
            // sees.
            DevtoolsCommand::Screenshot { path } => {
                let Some(gpu) = self.screenshot_gpu.as_ref() else {
                    let _ = reply.send(DevtoolsResponse::Error {
                        message: "screenshot gpu unavailable".into(),
                    });
                    return;
                };
                if self.screenshotter.is_none() {
                    self.screenshotter = Some(crate::devtools::Screenshotter::new(
                        &gpu.pipelines,
                        Arc::clone(&gpu.queue),
                        Arc::clone(&gpu.text_system),
                        gpu.gpu_errors.clone(),
                    ));
                }
                // Reading the current frame off the present cycle is
                // desync-safe: `render_recorded()` clears only per-element
                // paint flags, while the authoritative marks live in the
                // dirty_registry (re-drained by the next real rebuild) and
                // the damage differ's `previous` is owned by the render
                // thread, which never sees this unpublished snapshot. The
                // single-threaded loop also forbids interleaving with a real
                // `FrameStep::run`.
                let mut snap = self.step.container.render_owned_snapshot_reusing(None);
                // Append the visible devtools cursor marker so a captured
                // frame shows where the synthetic pointer is, matching the
                // live window. The screenshot builds its own snapshot off
                // the present cycle, so the live frame-production overlay
                // append does not reach it — mirror it here.
                for (prim, _id) in self.step.devtools_cursor.primitives(self.step.frame_id) {
                    snap.primitives.push(prim);
                }
                let shooter = self
                    .screenshotter
                    .as_mut()
                    .expect("screenshotter built above");
                match shooter.capture(
                    &snap.primitives,
                    &snap.boundary_slices,
                    self.step.size,
                    self.step.scale_factor as f32,
                ) {
                    Ok(img) => {
                        let (width, height) = (img.width(), img.height());
                        match img.save(path) {
                            Ok(()) => DevtoolsResponse::Wrote {
                                path: path.clone(),
                                width,
                                height,
                            },
                            Err(e) => DevtoolsResponse::Error {
                                message: format!("save {path}: {e}"),
                            },
                        }
                    }
                    Err(message) => DevtoolsResponse::Error { message },
                }
            }
            // A focus change moves the window's key state first, through
            // the `set_key` the window's focus events use, so the
            // ambient policy and the scheduler see it; the container
            // dispatch and its reply stay the executor's.
            DevtoolsCommand::WindowFocus { focused } => {
                self.set_key(*focused);
                crate::devtools::execute(&mut self.step.container, &command)
            }
            _ => {
                // Position the visible cursor overlay at the same point
                // the executor will inject input, so a human watching the
                // window sees where the synthetic pointer lands. Drag uses
                // its destination point. Resolution failure leaves the
                // overlay where it was; `execute` still reports the error.
                self.update_devtools_cursor(&command);
                crate::devtools::execute(&mut self.step.container, &command)
            }
        };
        let _ = reply.send(response);
    }

    /// Update the visible cursor overlay for a synthetic-input command.
    /// Move/terminal phases position the marker; press/click phases also arm
    /// the brief flash ring. Non-pointer commands are ignored.
    #[cfg(feature = "devtools")]
    fn update_devtools_cursor(&mut self, command: &crate::devtools::DevtoolsCommand) {
        use crate::devtools::resolve_point;

        let Some(action) = devtools_cursor_action(command) else {
            return;
        };
        let target = match action {
            DevtoolsCursorAction::Move(target) | DevtoolsCursorAction::Flash(target) => target,
        };
        let Some((x, y)) = resolve_point(&self.step.container, target) else {
            return;
        };
        match action {
            DevtoolsCursorAction::Move(_) => self.step.devtools_cursor.moved_to(x, y),
            DevtoolsCursorAction::Flash(_) => {
                self.step
                    .devtools_cursor
                    .clicked_at(x, y, self.step.frame_id);
            }
        }
    }

    /// Update the scale factor for the window.
    pub fn set_scale_factor(&mut self, scale_factor: f64) {
        self.step.set_scale_factor(scale_factor);
    }

    /// Run the window's frame loop on the calling thread, the window's UI
    /// thread, until the host signals `SHUTDOWN` (the window closed or the
    /// app is exiting) or the event channel disconnects (every sender
    /// dropped); then stop the link and join the render thread.
    ///
    /// Each iteration takes one clock sample, then the channel bits
    /// (`EVENT`, `DEVTOOLS`, `SHUTDOWN`) and drains what they announce:
    /// devtools requests, then one bounded event batch. Between the two it
    /// reads the host's OS activity flags, on every iteration whatever woke
    /// it, so a change no event carries still applies (DLH-i). It then
    /// handles the other wake bits (link ticks, deadlines, lane-request
    /// edges, `STATE`, render retries), feeds the scheduler the presented
    /// feedback the render thread stored meanwhile (it raises no wake of its
    /// own), reads the registry's pending lane requests (content demand,
    /// which waits for L(k)) and the registrations' next wake, and asks the
    /// frame scheduler.
    /// `Produce` runs the frame step at once and loops. `WaitUntil` arms on
    /// the link thread the earlier of its instant and the due instant of a
    /// present retry still owed (H-3). `Idle` arms an owed retry's due
    /// instant, else disarms a deadline the loop no longer waits for. The
    /// loop parks on the wake slot only when the scheduler has nothing due,
    /// so it never parks with a due frame (HOST-15), and nothing on the
    /// frame path waits on a timer (MR-01) or awaits (`render_cadence_gate`).
    ///
    /// A `Produce` loops to the top without parking, so an overrunning
    /// window (every step longer than its slot) still sees `SHUTDOWN`, a
    /// disconnected channel and devtools requests on every iteration. The
    /// thread is the window's own: the loop yields to nothing.
    ///
    /// An event sent between the channel take and the drain is handled by
    /// the drain and leaves its `EVENT` bit set, so the next park returns at
    /// once into one iteration with no event: the price of taking the bit
    /// before the drain, which is what makes a lost event impossible. A
    /// disconnect the batch drains sets `EVENT` again for the same reason
    /// (`process_event_batch`), so the next iteration ends the loop.
    pub fn run(mut self) {
        let mut woke = false;
        loop {
            let now = self.clock.now();
            #[cfg(feature = "testing")]
            if let Some(probe) = &self.probe {
                probe.iteration();
            }
            let parked = std::mem::take(&mut woke);
            if parked {
                self.note_loop_wake(now);
            }
            // The channel bits first: a send after this take sets its bit
            // again, so no park misses a queued event or request. The
            // reasons pending here had landed by the clock sample, to
            // within the instructions between the two.
            let (channels, at_sample) = self.wake.take_channels_seen();
            if channels.contains(WakeReason::SHUTDOWN) {
                break;
            }
            #[cfg(feature = "devtools")]
            if channels.contains(WakeReason::DEVTOOLS) {
                self.serve_pending_devtools();
            }
            self.observe_os_activity();
            #[cfg(feature = "metrics")]
            {
                self.took = TookForStart::default();
            }
            match self.event_rx.try_recv() {
                Ok(first) => {
                    #[cfg(feature = "metrics")]
                    {
                        self.took.events = true;
                    }
                    self.step.container.scheduler().resume_reclaim();
                    self.process_event_batch(first, now);
                }
                Err(TryRecvError::Empty) => {}
                // Every sender dropped: the window closed.
                Err(TryRecvError::Disconnected) => break,
            }
            self.observe_presented();
            self.observe_wake(now, LoopSample { parked, at_sample });
            self.observe_retry(now);
            self.observe_registrations(now);
            match self.scheduler.step(now) {
                Decision::Produce(produce) => {
                    #[cfg(feature = "metrics")]
                    {
                        if waited_inside_slot(&produce.info, self.waited_until.take()) {
                            self.timings
                                .note_slot_outcome(kui_frame::SlotOutcome::WaitedForLatch);
                        }
                        if parked {
                            self.note_frame_start(now, &produce);
                        }
                        self.planned = None;
                    }
                    self.produce(&produce, now);
                    continue;
                }
                Decision::WaitUntil(at) => {
                    // H-3: a re-produce owed before `at` wakes the loop too.
                    let armed = self.retry.due().map_or(at, |due| due.min(at));
                    #[cfg(feature = "metrics")]
                    {
                        self.waited_until = Some(at);
                        self.planned = (armed == at)
                            .then(|| self.scheduler.wait_cause(now))
                            .flatten()
                            .filter(|cause| *cause != kui_frame::WaitCause::Registration)
                            .map(|cause| (at, cause));
                    }
                    self.arm(armed);
                    self.step.container.scheduler().reclaim();
                    if !self.scheduler.wants_link() {
                        self.step.container.scheduler().shrink_idle_capacity(now);
                        self.step.container.shrink_idle_capacity(now);
                    }
                }
                Decision::Idle => {
                    #[cfg(feature = "metrics")]
                    {
                        self.waited_until = None;
                        self.planned = None;
                    }
                    self.step.container.scheduler().reclaim();
                    match self.retry.due() {
                        Some(due) => self.arm(due),
                        None => self.disarm(),
                    }
                    self.step.container.scheduler().shrink_idle_capacity(now);
                    self.step.container.shrink_idle_capacity(now);
                }
            }
            self.sync_link();
            self.before_park(now);
            // Parked means the wait blocked: it returns at once on a bit
            // set during this iteration's work (a tick, a deadline, an
            // event's bit left set by the batch), whose wake is then busy
            // time, not a parked wake. A bit set between this load and the
            // park is a sub-microsecond window. Only the metrics read it.
            #[cfg(feature = "metrics")]
            let blocks = self.wake.pending().is_empty();
            #[cfg(not(feature = "metrics"))]
            let blocks = true;
            self.wake.wait();
            woke = blocks;
        }
        self.link.stop();
        self.step.shutdown();
        // Field-drop order unmounts the container before the registry guard
        // drains it, on this path and on an unwind.
    }

    /// Execute a devtools request. Injected commands can change the view
    /// invisibly to the registry, so it forces a Rebuild-lane frame.
    #[cfg(feature = "devtools")]
    fn serve_devtools(&mut self, request: crate::devtools::DevtoolsRequest) {
        // Outside activity for a parked destructor chain, like an event. The
        // lane below is posted on the wake slot directly, not through the
        // binding, and an occluded window produces no frame to reset the
        // chain, so the request resumes it here.
        self.step.container.scheduler().resume_reclaim();
        self.handle_devtools_request(request);
        self.wake.signal(WakeReason::REBUILD);
    }

    /// Serve every queued devtools request without waiting.
    #[cfg(feature = "devtools")]
    fn serve_pending_devtools(&mut self) {
        while let Some(request) = self.devtools_rx.as_mut().and_then(|rx| rx.try_recv().ok()) {
            self.serve_devtools(request);
        }
    }

    /// Process one event and a bounded number of queued events.
    #[allow(
        clippy::iter_with_drain,
        reason = "`drain(..)` keeps the batch's storage for the next batch; \
                  `into_iter()` would free it and the next batch would allocate"
    )]
    fn process_event_batch(&mut self, first_event: WindowEvent, now: Instant) {
        let mut drain =
            CoalescedWindowEventDrain::with_output(std::mem::take(&mut self.event_batch));
        drain.push(first_event);
        let max_events = self.latency_profile.max_events_per_frame().max(1);
        let mut drained = 1;
        while drained < max_events {
            match self.event_rx.try_recv() {
                Ok(event) => {
                    drain.push(event);
                    drained += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The last sender dropped, and its `EVENT` bit was taken
                    // at the top of this iteration with the bits of the
                    // events this batch drained. Set it again, so the next
                    // wait returns at once and the next iteration's
                    // `try_recv` sees the disconnect and ends the loop: a
                    // closed channel never leaves the loop parked with no
                    // bit set.
                    self.wake.signal(WakeReason::EVENT);
                    break;
                }
            }
        }
        if drained == max_events && (!self.event_rx.is_empty() || self.event_rx.is_disconnected()) {
            // The budget left events queued, or a disconnect behind the last
            // event it drained, which no `try_recv` here saw. The bits their
            // sends and the last sender's drop set were taken at the top of
            // this iteration, so wake the next one. A drop before that take
            // is visible to these reads, since the take read its bit; a send
            // or a drop after it sets `EVENT` itself, so an empty, open
            // queue needs no wake.
            self.wake.signal(WakeReason::EVENT);
        }
        let (mut events, stats): (Vec<WindowEvent>, crate::event::EventDrainStats) = drain.finish();
        metrics().record_event_drain(
            stats.input_events as u64,
            stats.output_events as u64,
            stats.coalesced_events as u64,
        );
        #[cfg(feature = "testing")]
        if let Some(probe) = &self.probe {
            probe.events(stats.input_events as u64);
        }
        for event in events.drain(..) {
            self.process_event(event, now);
        }
        self.event_batch = events;
    }

    /// Feed the render thread's newest presented feedback, if any, to the
    /// scheduler, and its frame's render cost and the newest frame-tagged
    /// GPU time to the late latch's join.
    ///
    /// The render thread stores them without a wake ([`WakeSlot::presented`]),
    /// so this runs on every iteration, whatever woke it, before the
    /// scheduler decides: the scheduler sees the feedback at the same
    /// decision it would have seen it at had the store woken the loop.
    fn observe_presented(&mut self) {
        if let Some(presented) = self.wake.take_presented() {
            #[cfg(feature = "testing")]
            if let Some(probe) = &self.probe {
                probe.presented(presented.frame_id);
            }
            // A present succeeded: the screen is current, so a retry still
            // owed is moot and the failure run is over (H-3).
            self.retry.reset();
            self.presented = true;
            // The render thread stored this present's GPU sample before
            // the feedback, so the sample read here is this present's or a
            // later one's.
            let term = self.latch_gpu_term();
            let joined =
                self.cost_join
                    .note_render(presented.frame_id, presented.render_cost, term);
            self.scheduler.observe(SchedulerEvent::Presented(presented));
            self.feed_joined(joined);
        }
        if let Some((frame_id, from_submit)) = self.wake.take_gpu_frame_cost() {
            let cap = self.scheduler.config().period;
            let joined = self.cost_join.note_gpu(frame_id, from_submit, cap);
            self.feed_joined(joined);
        }
        // L5: the render thread's learned m, once it learned one. An
        // unchanged m costs the scheduler one compare.
        if let Some(reserve) = self.wake.latch_reserve() {
            self.scheduler
                .observe(SchedulerEvent::LatchReserve(reserve));
        }
        #[cfg(feature = "metrics")]
        self.step
            .note_latch_join_losses(self.cost_join.lapped(), self.cost_join.abandoned());
    }

    /// Feed a frame the join completed to the late latch's estimator,
    /// and with `metrics` carry its GPU term to its record.
    fn feed_joined(&mut self, joined: Option<JoinedCosts>) {
        let Some(joined) = joined else {
            return;
        };
        self.scheduler.observe(SchedulerEvent::StageCosts {
            u: joined.ui,
            r: joined.render,
            g: joined.gpu,
        });
        #[cfg(feature = "metrics")]
        self.step.note_latch_joined(joined);
    }

    /// Drain wake bits into scheduler events. RECLAIM carries no demand;
    /// cancelled captures drop before waiting or after a producing frame.
    fn observe_wake(&mut self, now: Instant, sample: LoopSample) {
        #[cfg(not(feature = "metrics"))]
        let _ = sample;
        let reasons = self.wake.take();
        if reasons.is_empty() {
            return;
        }
        #[cfg(feature = "testing")]
        if let Some(probe) = &self.probe {
            probe.wake(
                reasons.contains(WakeReason::LINK),
                reasons.contains(WakeReason::DEADLINE),
                reasons.contains(WakeReason::RETRY),
            );
            if reasons.contains(WakeReason::DEFERRED) {
                probe.deferred_wake();
            }
        }
        // A lane is not in this list. A request that wakes the window
        // resumes a parked destructor chain where it is made
        // (`SchedulerBinding::signal`, `serve_devtools`), once; a frame the
        // lane leads to resets the chain as well (an occluded window
        // produces none). Resumed here too, a request whose thread was
        // descheduled between its resume and its wake was granted its passes
        // twice, and a destructor's own request reset its own limit an
        // iteration later.
        if reasons.contains(WakeReason::LINK)
            || reasons.contains(WakeReason::DEADLINE)
            || reasons.contains(WakeReason::RETRY)
            || reasons.contains(WakeReason::DEFERRED)
        {
            self.step.container.scheduler().resume_reclaim();
        }
        // Only the armed deadline's own wake clears it. A deadline armed
        // earlier can come due after an iteration's take and before its
        // `arm` replaced it: that wake then arrives with the new deadline
        // still armed on the link, which `Idle` must still disarm.
        if reasons.contains(WakeReason::DEADLINE)
            && let Some(fired) = self.wake.take_deadline()
            && self.armed == Some(fired)
        {
            self.armed = None;
            // Timed only when it had fired by the clock sample: one that
            // fired after it landed while this iteration worked (the
            // tracker counts a deadline later than the sample the same
            // way).
            #[cfg(feature = "metrics")]
            if !sample.at_sample.contains(WakeReason::DEADLINE) {
                self.step.note_deadline_landed_while_busy();
            } else if sample.parked {
                self.step.note_timed_wake(fired, now);
                // One that fired after the sample started nothing yet.
                self.took.deadline = (fired <= now).then_some(fired);
            }
        }
        if reasons.contains(WakeReason::LINK)
            && let Some((tick, delivered)) = self.wake.take_link_counted()
        {
            #[cfg(feature = "metrics")]
            if self.link_running {
                let taken = sample.tick_taken();
                self.step.note_link_tick(&tick, delivered, taken, now);
                if taken == kui_frame::TickTaken::Parked {
                    self.took.tick = Some(tick.timestamp);
                }
            }
            #[cfg(not(feature = "metrics"))]
            let _ = delivered;
            self.step.note_native_period(tick.native_period);
            self.scheduler.observe(SchedulerEvent::Link(tick));
            // V1-D21: the link-slot accountant re-phases on the link's own ticks.
            #[cfg(feature = "metrics")]
            self.timings.note_link_tick(tick.timestamp, tick.period);
        }
        let lanes = reasons.lanes();
        // An occluded window owes no re-produce, also for a present that
        // was on its way when it was covered and failed after: the
        // exposure frame repaints with full damage (H-3).
        if reasons.contains(WakeReason::RETRY) && !self.activity.occluded {
            // H-3: every transient present failure signals; the backoff
            // decides when its re-produce is due (`observe_retry`). A
            // present stored before the signal ends the run first: the
            // render thread stores before it signals, and the take of the
            // bits above made that store visible. Taken on a later
            // iteration, it would end the run this failure extends and
            // drop the retry the failure owes.
            self.observe_presented();
            let period = self.scheduler.config().period;
            if self.presented {
                self.retry.fail(now, period);
            } else {
                self.retry.fail_first_frame(now, period);
            }
        }
        // ADR-047 rule 2: the renderer deferred render work that fits
        // a later frame, and its region is in the compositor's damage. A
        // Paint frame records the unchanged tree, and its present draws the
        // region. The scheduler serves the request in the next free slot,
        // so a renderer that defers every frame gets one frame per slot. An
        // occluded window owes none: exposure repaints with full damage.
        if reasons.contains(WakeReason::DEFERRED) && !self.activity.occluded {
            self.request(Lane::Paint, now);
        }
        if !lanes.is_empty() {
            self.step.request_lanes(lanes);
            self.demand(lanes, now);
        }
        // A no-lane wake with marks pending is content demand (demand-api's
        // `pending_marks` rider): an async write or an input handler marked.
        // So is one with accessibility subtrees left to build (FW1'), whose
        // deferral sent it. The step's clean check reads the marks itself,
        // and a clean step continues the accessibility build.
        if reasons.contains(WakeReason::STATE) && self.step.has_deferred_work() {
            let mut rebuild = FrameDemand::EMPTY;
            rebuild.insert(Lane::Rebuild);
            self.demand(rebuild, now);
        }
    }

    /// Post the re-produce a transient present failure owes, once it is due
    /// (H-3): Paint demand that the step publishes on a clean tree too
    /// (`retry_pending`, audits C4 + C6). A re-produce owed later is armed
    /// as the loop's deadline in `run`.
    fn observe_retry(&mut self, now: Instant) {
        if self.retry.take_due(now) {
            self.step.retry_pending = true;
            self.request(Lane::Paint, now);
        }
    }

    /// Report the registrations' next wake, as kui-frame's host contract
    /// asks: `Continue` for a registration due every slot, `WaitUntil(t)`
    /// for the earliest parked one even when its deadline is already due,
    /// and `Break` when none is active. Only the every-slot case starts the
    /// display link: a caret or capped Ambient deadline needs one wake.
    /// The frame that starts at a parked registration's deadline fires it,
    /// also mid-slot: the registry
    /// reads deadlines against `FrameInfo::now`. A due registration makes an
    /// `Animation` frame at the slot start, or at L(k) while the pointer is
    /// active (an event in the previous two slots, or its next event may
    /// land before L(k)), so a pointer event before L(k) renders at once in
    /// a frame whose `fire` also runs it. Lane requests are not
    /// registrations: they wait for L(k) as content demand (decision 7,
    /// V1-D09).
    ///
    /// The registry is the source of truth for lane requests. A request
    /// wakes the loop only on its clear-to-pending edge (L1), so its lanes
    /// are read here on every iteration, one atomic load, and stay demand
    /// until a `fire` drains them, whatever became of that one wake.
    fn observe_registrations(&mut self, now: Instant) {
        let binding = self.step.container.scheduler();
        let requested = binding.requested_lanes();
        let flow = match binding.next_registration_wake() {
            None => ControlFlow::Break,
            Some((_, true)) => ControlFlow::Continue,
            Some((at, false)) => ControlFlow::WaitUntil(at),
        };
        if !requested.is_empty() {
            self.demand(requested, now);
        }
        if flow == ControlFlow::Continue {
            self.note_demand(now);
        }
        self.scheduler.observe(SchedulerEvent::Registrations(flow));
    }

    /// Run the frame step for a `Produce` decision and report its cost.
    fn produce(&mut self, produce: &Produce, now: Instant) {
        #[cfg(any(feature = "metrics", feature = "testing"))]
        {
            self.demand_pending = false;
        }
        if self.activity.occluded {
            // Defensive: `FrameScheduler::step` answers `Idle` while
            // occluded, so this does not run. An occluded window presents
            // nothing; un-occlusion stages full damage and a Geometry demand,
            // which produces the next frame.
            //
            // Invariant (L1): this is the only produce path that does not
            // call `fire`, because `FrameStep::run` fires first. The
            // registry's lane-request bits therefore stay set here, and
            // edge-gated requests send no further wakes while they do.
            // Un-occlusion's Geometry demand produces, and its `fire` drains
            // the bits; `observe_registrations` also keeps them demand.
            return;
        }
        if let Some(by) = self.first_frame_by
            && now >= by
        {
            // A new window still not reported visible after the flat retry:
            // taken to be hidden after all (another Space, minimised, the
            // app hidden). It builds nothing more until it is reported
            // visible, which exposes it as any occluded window.
            self.first_frame_by = None;
            self.held_frame_stale();
            self.set_activity(ActivityState {
                occluded: true,
                ..self.activity
            });
            self.step.clear_consumed_input();
            return;
        }
        let _reclaim = self._registry_shutdown.0.defer_reclaim();
        let outcome = self.step.run(produce, now);
        if self.release_after_produce {
            // The frame at the geometry that came before the report is
            // published (or nothing was owed): let the render thread show it.
            self.release_after_produce = false;
            if let Some(release) = self.first_present.take() {
                release.window_visible();
            }
        }
        #[cfg(feature = "testing")]
        if let Some(probe) = &self.probe {
            let published = match outcome {
                StepOutcome::Published { frame_id, .. } => Some(frame_id),
                StepOutcome::Clean => None,
            };
            probe.produced(
                super::testing::ProducedFrame {
                    slot: produce.info.slot.0,
                    kind: produce.info.kind,
                    at: now,
                    period: produce.info.period,
                    published: published.is_some(),
                    deferrals_total: self.step.deferrals_total(),
                    stalled_deferrals: self.step.stalled_deferrals(),
                },
                published,
            );
        }
        // A clean step reports no `Completed`: kui-frame counts it as
        // published, so it keeps its slot and cannot spin (decision 6).
        if let StepOutcome::Published { frame_id, ui } = outcome {
            // Decision 1 and the join: u waits in the join for the same frame's r
            // (the render thread's check plus its time from the end of the
            // selection to the present call's return) and g (its GPU time
            // after that return, G-time); h and a are in kui-frame's latch
            // reserve (latch_reserve, rule R1).
            self.cost_join.note_ui(frame_id, ui);
            self.scheduler.observe(SchedulerEvent::Completed {
                published: Some(frame_id),
            });
        }
    }

    /// Where the late latch takes the GPU term of the frame just presented
    /// (G-time): the render thread's sample through [`gpu_term`], or the
    /// budget when `KUI_GPU_COST=budget` (devtools) asks for the A/B arm.
    fn latch_gpu_term(&self) -> GpuTerm {
        let budget = self.scheduler.budgets().gpu;
        let term = gpu_term(self.wake.gpu_cost(), budget);
        #[cfg(feature = "devtools")]
        let term = self.gpu_cost_source.term(term, budget);
        term
    }

    /// Arm the scheduler's deadline on the link thread. Re-arming replaces
    /// the pending deadline there, so a stale one never fires.
    fn arm(&mut self, at: Instant) {
        if self.armed != Some(at) {
            self.link.arm_deadline(at);
            self.armed = Some(at);
        }
    }

    /// Drop the deadline armed on the link: with nothing pending, the loop
    /// no longer waits for it. A frame produced ahead of the deadline armed
    /// for it leaves that deadline armed: on a punctual link, each frame its
    /// tick produced, ahead of the backup deadline at the slot start plus
    /// the tick grace (a late link has no such backup: its slots start at
    /// the deadline itself). Occlusion leaves one armed too; unless
    /// disarmed, it would wake the idle loop once more. Only an armed
    /// deadline costs the link's lock.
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
                #[cfg(feature = "metrics")]
                self.step.restart_link_lateness();
            } else {
                self.link.stop();
            }
            self.link_running = want;
        }
    }

    /// Bookkeeping just before the loop waits at `now`.
    ///
    /// With `metrics`, a wait with no demand noted since the last `Produce`
    /// releases link-slot demand: a lane the last frame fired keeps demand
    /// only while its registration stays due (`observe_registrations` notes
    /// it again each iteration). With `testing`, report the park (demand
    /// pending in a visible window, no deadline armed and the link stopped
    /// is the HOST-15 shape) and apply the injected delay.
    fn before_park(&mut self, now: Instant) {
        #[cfg(feature = "metrics")]
        if !self.demand_pending {
            self.timings.note_demand(now, false);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = now;
        #[cfg(feature = "testing")]
        {
            let pending_unarmed = !self.activity.occluded
                && self.demand_pending
                && self.armed.is_none()
                && !self.link_running;
            if let Some(probe) = &self.probe {
                probe.park(pending_unarmed);
            }
            if !self.park_delay.is_zero() {
                std::thread::sleep(self.park_delay);
            }
        }
    }

    /// Frame demand arrived at `now`.
    fn demand(&mut self, demand: FrameDemand, now: Instant) {
        self.scheduler.observe(SchedulerEvent::Demand(demand));
        self.note_demand(now);
    }

    /// Link-slot demand note (`metrics`) and the testing park check.
    fn note_demand(&mut self, now: Instant) {
        #[cfg(feature = "metrics")]
        if !self.activity.occluded {
            self.timings.note_demand(now, true);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = now;
        #[cfg(any(feature = "metrics", feature = "testing"))]
        {
            self.demand_pending = true;
        }
    }

    /// A parked iteration is producing: file the frame's start under what
    /// started it, when the scheduler had planned it for an instant and
    /// this wake was that instant's (the armed L(k) or backup deadline, or
    /// the tick a backup stood in for). Retry deadlines, registration
    /// waits and frames an event started are not filed. A filed start
    /// refreshes the learned reserve's floor on the wake slot (L5): two
    /// percentiles of 32 buckets and one store.
    #[cfg(feature = "metrics")]
    fn note_frame_start(&mut self, now: Instant, produce: &Produce) {
        use kui_frame::{FrameStart, WaitCause};
        let took = self.took;
        let Some((at, cause)) = self.planned else {
            return;
        };
        if took.events {
            return;
        }
        let start = match (took.deadline, took.tick, cause) {
            (Some(fired), _, WaitCause::Latch) if fired == at => (FrameStart::Latch, at),
            (Some(fired), _, WaitCause::Backup) if fired == at => (FrameStart::Backup, at),
            (None, Some(timestamp), WaitCause::Backup) => (FrameStart::Tick, timestamp),
            _ => return,
        };
        self.step.note_frame_start(start.0, start.1, now);
        // The chain overflows its slot when L(k) is clamped to V(k).
        let lateness = self.step.link_lateness();
        self.wake.note_reserve_floor(kui_frame::reserve_floor(
            lateness.frame_start(FrameStart::Latch),
            lateness.frame_start(FrameStart::Tick),
            produce.latch.at <= produce.info.begin,
        ));
    }

    /// Link-slot wake note (`metrics`).
    fn note_loop_wake(&self, now: Instant) {
        #[cfg(feature = "metrics")]
        self.timings.note_wake(now);
        #[cfg(not(feature = "metrics"))]
        let _ = now;
    }

    /// Request `lane` for the next frame, forcing it to render.
    fn request(&mut self, lane: Lane, now: Instant) {
        self.step.request(lane);
        let mut demand = FrameDemand::EMPTY;
        demand.insert(lane);
        self.demand(demand, now);
    }

    /// Geometry demand: staged geometry or full damage must ride a frame.
    fn observe_geometry(&mut self, now: Instant) {
        self.scheduler.observe(SchedulerEvent::Geometry);
        self.note_demand(now);
    }

    /// Update the activity state everywhere it is read.
    ///
    /// A change also asks for one produce attempt (demand-api decision 10):
    /// `next_registration_wake` skips policy-held registrations, so only a
    /// `fire` under the new state resumes them or repaints their rest state.
    /// No lane is requested from the step, so the attempt is clean unless
    /// something fires or marks.
    fn set_activity(&mut self, activity: ActivityState) {
        let changed = activity != self.activity;
        self.activity = activity;
        if activity.occluded {
            // Occlusion hands recovery to the un-occlude full-damage frame
            // (H-3): nothing is owed.
            self.retry.reset();
        }
        self.step.set_activity(activity);
        self.scheduler.observe(SchedulerEvent::Activity(activity));
        if changed {
            let mut attempt = FrameDemand::EMPTY;
            attempt.insert(Lane::Paint);
            self.scheduler.observe(SchedulerEvent::Demand(attempt));
        }
    }

    /// DLH-i: apply the host's newest OS flags. The host stores them before
    /// it signals `EVENT`, and this read follows the take of that bit, so a
    /// change applies at the latest one iteration after its signal,
    /// whatever the window's queue holds.
    ///
    /// The host's store (`OsActivityCell::replace`, `AcqRel`) is sequenced
    /// before its signal's `fetch_or`, and the loop's `take_channels` reads
    /// that bit with `Acquire` before this load, so the load sees the store.
    /// A signal after the take leaves `EVENT` set, so the next wait returns
    /// at once and the next iteration reads again. A flag stored with no
    /// signal applies at the next iteration, whatever wakes it. The read is
    /// one `Acquire` load of a byte; it allocates nothing.
    fn observe_os_activity(&mut self) {
        let read = self.os_activity.load();
        if read == self.os_seen {
            return;
        }
        self.os_seen = read;
        if let Some(next) = os_flags_after(self.activity, read.low_power, read.reduce_motion) {
            // V1-D17: the ambient policy and the scheduler read these.
            self.set_activity(next);
        }
    }

    /// The window became key, or stopped being key: a focus event, or the
    /// devtools `window_focus` command standing in for one.
    fn set_key(&mut self, key: bool) {
        self.set_activity(ActivityState {
            key,
            ..self.activity
        });
    }

    /// An input event stamped `timestamp`. The scheduler schedules it on its
    /// receive time; its event time (the OS event time the host stamped, or
    /// the receive time when it had none it could trust) feeds only the
    /// input-latency record. Every input informs the scheduler (the input
    /// rule needs pointer timing); only one that needs a frame forces the
    /// next step to render.
    fn input(&mut self, timestamp: EventTimestamp, pointer: bool, needs_frame: bool, now: Instant) {
        self.scheduler.observe(SchedulerEvent::Input {
            at: timestamp.instant,
            received: timestamp.received,
            pointer,
        });
        if needs_frame {
            self.step.note_input(timestamp, now, self.activity.occluded);
            self.note_demand(now);
        }
    }

    /// Update state for one window event, and tell the scheduler what it means.
    #[allow(clippy::too_many_lines)]
    fn process_event(&mut self, event: WindowEvent, now: Instant) {
        match event {
            WindowEvent::Resized { geometry } => {
                // Uncapped and link-driven (MR-15 step 1): resizes coalesce
                // into the staged geometry, and the scheduler produces one
                // frame per slot for it.
                self.step.stage_geometry(geometry, FullDamageReason::Resize);
                self.observe_geometry(now);
            }
            WindowEvent::ScaleFactorChanged { geometry } => {
                self.step
                    .stage_geometry(geometry, FullDamageReason::ScaleFactor);
                self.observe_geometry(now);
            }
            WindowEvent::RedrawRequested => self.request(Lane::Paint, now),
            WindowEvent::Occluded { occluded } => {
                if !occluded && let Some(release) = &self.first_present {
                    // A visibility report while the first present is held.
                    // The host releases it unless a geometry change came
                    // first; then this task does, once the frame at that
                    // geometry is published.
                    if self.step.pending_geometry.is_some() {
                        self.release_after_produce = true;
                    } else {
                        release.window_visible();
                        self.first_present = None;
                    }
                }
                let first_report = self.first_frame_by.take().is_some();
                if first_report && occluded {
                    // Reported occluded first: the held frame will be stale
                    // when the window is shown.
                    self.held_frame_stale();
                }
                if first_report && !occluded {
                    // A new window's first visibility report. The host has
                    // released the render thread, which presents the frame
                    // this task already built: nothing to build here.
                    #[cfg(feature = "metrics")]
                    self.timings.note_occluded(now, false);
                    return;
                }
                if self.activity.occluded == occluded {
                    return;
                }
                self.set_activity(ActivityState {
                    occluded,
                    ..self.activity
                });
                // The T3 fail-fast reads this (MOD-14).
                #[cfg(feature = "metrics")]
                self.timings.note_occluded(now, occluded);
                if occluded {
                    self.step.clear_consumed_input();
                    #[cfg(feature = "metrics")]
                    self.timings.note_demand(now, false);
                } else {
                    // The swap chain's back buffer is stale: repaint fully.
                    // The Geometry demand produces that frame; no winit
                    // redraw request (a synchronous main-thread dispatch).
                    self.step.stage_full_damage(FullDamageReason::InitialFrame);
                    self.observe_geometry(now);
                }
            }
            WindowEvent::ThemeChanged { scheme } => {
                if self.step.container.set_system_color_scheme(scheme) {
                    self.request(Lane::Rebuild, now);
                }
            }
            WindowEvent::Background { color } => {
                // One full-damage frame carries the colour; the Geometry
                // demand produces it, as for an un-occlusion.
                self.step.stage_background(color);
                self.observe_geometry(now);
            }
            WindowEvent::FrameIntervalChanged { interval } => {
                // One period, owned by the scheduler; the grid follows it.
                self.scheduler.observe(SchedulerEvent::Period(interval));
                self.link.set_period(interval);
            }
            WindowEvent::Input(ref input) => {
                match input {
                    InputEvent::WindowFocusGained { .. } => self.set_key(true),
                    InputEvent::WindowFocusLost { .. } => self.set_key(false),
                    _ => {}
                }
                let timestamp = input.timestamp();
                let pointer = matches!(
                    input,
                    InputEvent::MouseMoved { .. }
                        | InputEvent::MouseLeft { .. }
                        | InputEvent::WindowPointerEntered { .. }
                );
                let outcome = self.step.container.handle_input_outcome(input.clone());
                self.input(timestamp, pointer, needs_frame(&outcome), now);
                self.step.sync_after_input();
            }
            WindowEvent::PointerSignal(ref signal) => {
                let outcome = self
                    .step
                    .container
                    .handle_pointer_signal_input(signal.clone());
                self.input(signal.timestamp(), true, needs_frame(&outcome), now);
                self.step.sync_after_input();
            }
            WindowEvent::PointerGesture(ref gesture) => {
                let outcome = self
                    .step
                    .container
                    .handle_pointer_gesture_input(gesture.clone());
                self.input(gesture.timestamp(), true, needs_frame(&outcome), now);
                self.step.sync_after_input();
            }
            WindowEvent::WheelSequence(ref sequence) => {
                let outcome = self
                    .step
                    .container
                    .handle_wheel_sequence_input(sequence.clone());
                self.input(sequence.timestamp(), true, needs_frame(&outcome), now);
                self.step.sync_after_input();
            }
            // Accessibility requests stay a data-plane event, not device input.
            WindowEvent::AccessibilityAction(request) => {
                let result = self.step.container.handle_accessibility_action(&request);
                if result.is_handled() {
                    self.request(Lane::Rebuild, now);
                }
                self.step.sync_active_scene_state();
            }
        }
    }
}

/// Whether an input outcome needs a produced frame.
pub(super) fn needs_frame(outcome: &crate::component::EventOutcome) -> bool {
    outcome.needs_redraw()
        || outcome.needs_accessibility()
        || outcome.is_capture_request()
        || outcome.is_release_request()
}

/// Whether the frame `info` describes waited for an instant inside its own
/// slot before it was produced (A9's `WaitedForLatch`). Inside a slot the
/// scheduler waits for the latch point L(k), or for a registration
/// deadline (inferred from `Decision::WaitUntil`'s callers); a wait for the
/// slot's begin V(k), or one an event cut short, is not counted. A wait for
/// the next slot's entry, V(k+1) plus the tick grace (or plus the jitter
/// tolerance while the link does not tick), counts too when no tick ends
/// it first: from here it cannot be told from a wait for L(k+1).
#[cfg(any(feature = "metrics", test))]
fn waited_inside_slot(info: &kui_frame::FrameInfo, waited_until: Option<Instant>) -> bool {
    waited_until.is_some_and(|at| info.begin < at && at <= info.now)
}

/// The late latch's GPU stage cost while nothing is measured (before a
/// surface's first sample, off Metal, or four polls after the last sample
/// with no sentinel waiting): the G-time spike's measured 472 µs mean from
/// a frame's submit to the GPU starting the sentinel after it (headless M4
/// Pro), rounded up. An estimate for a real frame, well under the GPU
/// budget from 60 to 240 Hz (decision 12).
const UNMEASURED_GPU_COST: Duration = Duration::from_micros(500);

/// Where the late latch takes a presented frame's GPU term g from
/// (G-time), by the render thread's sample at its present.
/// - A fresh ring: the frame's own measured GPU time, which arrives one to
///   four frames later; the join takes it from the present call's return
///   and caps it at one period (the scheduler's): a stall longer than a
///   period cannot be hidden by latching earlier, so the cap keeps one
///   stall from holding the latch a period early for the estimator's whole
///   window.
/// - A stale ring (four polls without a sample while a sentinel waits):
///   the GPU budget, since the GPU is behind.
/// - Nothing measured: [`UNMEASURED_GPU_COST`], never above the budget.
pub(super) fn gpu_term(sample: GpuCostSample, budget: Duration) -> GpuTerm {
    match sample {
        GpuCostSample::Fresh(_) => GpuTerm::Measured,
        GpuCostSample::Stale => GpuTerm::Fixed(budget),
        GpuCostSample::Unmeasured => GpuTerm::Fixed(UNMEASURED_GPU_COST.min(budget)),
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
/// Past it the window is taken to be hidden after all, and per-period
/// retries would only spend power. A new window not reported visible by
/// then is treated as occluded, for the same reason: it stops building
/// frames nobody sees.
const FIRST_FRAME_FLAT_RETRY: Duration = Duration::from_millis(250);

/// When the re-produce a transient present failure owes is due (H-3).
///
/// The render thread signals `RETRY` on every transient skip (a lost or
/// outdated swapchain, an acquire timeout, a validation failure). The
/// first failure of a run is retried at once; each further one waits 1, 2,
/// 4, 8, 16, then 32 native periods. A retry that fails again is therefore
/// retried until a present succeeds, the window is occluded or it closes,
/// and a persistent failure costs at most one extra frame per 32 periods.
/// A present or occlusion ends the run, and so do 64 periods without a
/// failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RetryBackoff {
    /// Failures in the current run.
    failures: u32,
    /// When the run's last failure arrived.
    last: Option<Instant>,
    /// When the owed re-produce is due, if one is owed.
    due: Option<Instant>,
    /// When the run's first failure of a window's first frame arrived
    /// (`fail_first_frame`).
    flat_since: Option<Instant>,
}

impl RetryBackoff {
    /// A transient failure arrived at `now`; `period` is the native period.
    /// Returns when the owed re-produce is due: this failure's, or an
    /// earlier one still owed.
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

    /// A failure of the window's first frame arrived at `now`: retried at
    /// once, then one native period after each repeat, not backed off, for
    /// [`FIRST_FRAME_FLAT_RETRY`] from the run's first such failure; after
    /// that, as [`Self::fail`]. Returns when the owed re-produce is due.
    fn fail_first_frame(&mut self, now: Instant, period: Duration) -> Instant {
        let since = *self.flat_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= FIRST_FRAME_FLAT_RETRY {
            return self.fail(now, period);
        }
        // The run's failure count stays 0, so once the window ends the run
        // backs off from its start: at once, then 1, 2, 4 periods.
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

    /// A present succeeded, or the window was covered: nothing is owed and
    /// the run is over.
    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::WindowGeometry;
    use crate::render::PendingWindowGeometry;

    #[cfg(feature = "devtools")]
    #[test]
    fn split_pointer_commands_drive_visible_devtools_cursor_phases() {
        use crate::devtools::{DevtoolsCommand, Target};

        let target = || Target::Point { x: 10.0, y: 20.0 };
        assert!(matches!(
            devtools_cursor_action(&DevtoolsCommand::PointerDown { target: target() }),
            Some(DevtoolsCursorAction::Flash(_)),
        ));
        assert!(matches!(
            devtools_cursor_action(&DevtoolsCommand::PointerMove { target: target() }),
            Some(DevtoolsCursorAction::Move(_)),
        ));
        assert!(matches!(
            devtools_cursor_action(&DevtoolsCommand::PointerUp { target: target() }),
            Some(DevtoolsCursorAction::Move(_)),
        ));
        assert!(devtools_cursor_action(&DevtoolsCommand::WindowFocus { focused: false }).is_none());
    }

    #[test]
    fn scale_factor_geometry_preserves_logical_size_and_grows_surface_target() {
        let pending = PendingWindowGeometry::new(
            WindowGeometry::from_logical_pixels(800, 600, 2.0),
            FullDamageReason::ScaleFactor,
        );

        assert_eq!(pending.geometry.logical_size, Size::new(800.0, 600.0));
        assert_eq!(pending.geometry.physical_size(), (1600, 1200));
        assert_eq!(pending.damage_reason, FullDamageReason::ScaleFactor);
    }

    #[test]
    fn scale_factor_geometry_preserves_logical_size_and_shrinks_surface_target() {
        let pending = PendingWindowGeometry::new(
            WindowGeometry::from_logical_pixels(800, 600, 1.0),
            FullDamageReason::ScaleFactor,
        );

        assert_eq!(pending.geometry.logical_size, Size::new(800.0, 600.0));
        assert_eq!(pending.geometry.physical_size(), (800, 600));
        assert_eq!(pending.damage_reason, FullDamageReason::ScaleFactor);
    }

    #[test]
    fn resized_geometry_uses_resize_damage_reason() {
        let pending = PendingWindowGeometry::new(
            WindowGeometry::from_logical_pixels(1024, 768, 1.5),
            FullDamageReason::Resize,
        );

        assert_eq!(pending.geometry.logical_size, Size::new(1024.0, 768.0));
        assert_eq!(pending.geometry.physical_size(), (1536, 1152));
        assert_eq!(pending.damage_reason, FullDamageReason::Resize);
    }

    /// G-time (decision 12) and the join: a fresh ring waits for the frame's own
    /// measured GPU time (the join caps it at a period); a stale ring takes
    /// the GPU budget; nothing measured takes a constant well under the
    /// budget, never above it.
    #[test]
    fn the_gpu_term_follows_the_sample_and_its_cause() {
        // The GPU budget at 120 Hz (2.5 ms) and at 400 Hz (269,232 ns),
        // both computed with m = 1.5 ms.
        let budget = Duration::from_micros(2_500);
        assert_eq!(
            gpu_term(GpuCostSample::Fresh(Duration::from_micros(640)), budget),
            GpuTerm::Measured,
            "the frame's own GPU time, not the newest one's"
        );
        assert_eq!(
            gpu_term(GpuCostSample::Stale, budget),
            GpuTerm::Fixed(budget),
            "a GPU four frames behind keeps the budget"
        );
        assert_eq!(
            gpu_term(GpuCostSample::Unmeasured, budget),
            GpuTerm::Fixed(UNMEASURED_GPU_COST),
            "nothing measured: a constant well under the budget"
        );
        assert!(
            UNMEASURED_GPU_COST * 4 < budget,
            "well under: a fifth at 120 Hz"
        );
        let budget_400 = Duration::from_nanos(269_232);
        assert_eq!(
            gpu_term(GpuCostSample::Unmeasured, budget_400),
            GpuTerm::Fixed(budget_400),
            "never above the budget"
        );
    }

    /// H-3: the first failure of a run is retried at once, a repeat waits
    /// 1, 2, 4, 8, 16, then 32 native periods; 64 quiet periods or a
    /// present end the run.
    #[test]
    fn a_retry_backs_off_to_its_cap_and_a_quiet_run_or_a_present_ends_it() {
        let period = Duration::from_millis(8);
        let mut backoff = RetryBackoff::default();
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..8 {
            let due = backoff.fail(now, period);
            assert!(backoff.take_due(due), "owed until taken");
            waits.push((due - now).as_nanos() / period.as_nanos());
            now = due;
        }
        assert_eq!(waits, [0, 1, 2, 4, 8, 16, 32, 32]);
        now += period * RETRY_FORGET_SLOTS;
        assert_eq!(
            backoff.fail(now, period),
            now,
            "64 quiet periods end the run"
        );
        assert!(backoff.take_due(now));
        assert_eq!(backoff.fail(now, period), now + period, "the run goes on");
        backoff.reset();
        assert_eq!(backoff.due(), None, "a present owes nothing");
        assert_eq!(backoff.fail(now, period), now, "and starts a new run");
    }

    /// H-3: a re-produce is owed once, from its due instant; a failure
    /// while one is owed keeps the earlier one.
    #[test]
    fn a_retry_is_owed_once_from_its_due_instant() {
        let period = Duration::from_millis(8);
        let now = Instant::now();
        let mut backoff = RetryBackoff::default();
        assert_eq!(backoff.fail(now, period), now);
        assert_eq!(backoff.fail(now, period), now, "the earlier one is kept");
        assert!(backoff.take_due(now));
        assert!(!backoff.take_due(now), "owed once");
        let due = backoff.fail(now, period);
        assert_eq!(due, now + period * 2);
        assert!(!backoff.take_due(due - Duration::from_nanos(1)));
        assert!(backoff.take_due(due));
        assert_eq!(backoff.due(), None);
    }

    /// Only macOS waits for the visibility report: there wgpu refuses a
    /// drawable until it, and winit sends it. Elsewhere wgpu does not
    /// refuse, and winit may never send the report (Windows, Wayland), so a
    /// window that waited would never draw.
    #[test]
    fn only_a_macos_window_draws_first_on_its_visibility_report() {
        assert!(new_window_first_frame_on_visible(true));
        assert!(!new_window_first_frame_on_visible(false));
        assert_eq!(NEW_WINDOW_FIRST_FRAME_ON_VISIBLE, cfg!(target_os = "macos"));
    }

    /// A window's first frame: a failure is retried at once, each repeat
    /// one native period after it, until `FIRST_FRAME_FLAT_RETRY` after the
    /// run's first failure; then the run backs off as any other.
    #[test]
    fn a_first_frame_failure_is_retried_every_period_until_its_flat_window_ends() {
        let period = Duration::from_millis(8);
        let mut backoff = RetryBackoff::default();
        let start = Instant::now();
        let mut now = start;
        let mut flat = Vec::new();
        while now < start + FIRST_FRAME_FLAT_RETRY {
            let due = backoff.fail_first_frame(now, period);
            assert!(backoff.take_due(due), "owed until taken");
            flat.push((due - now).as_nanos() / period.as_nanos());
            now = due;
        }
        assert_eq!(flat[0], 0, "the first failure is retried at once");
        assert!(flat.len() > 30, "{flat:?}");
        assert!(
            flat[1..].iter().all(|&wait| wait == 1),
            "every repeat waits one period: {flat:?}"
        );
        let mut waits = Vec::new();
        for _ in 0..4 {
            let due = backoff.fail_first_frame(now, period);
            assert!(backoff.take_due(due));
            waits.push((due - now).as_nanos() / period.as_nanos());
            now = due;
        }
        assert_eq!(waits, [0, 1, 2, 4], "past the window, the run backs off");
        backoff.reset();
        assert_eq!(
            backoff.fail_first_frame(now, period),
            now,
            "a reset opens a new window"
        );
        assert_eq!(backoff.fail_first_frame(now, period), now, "owed once");
        assert!(backoff.take_due(now));
        assert_eq!(backoff.fail_first_frame(now, period), now + period);
    }

    const PERIOD: Duration = Duration::from_millis(8);

    /// A window task with no window, no GPU and no link, which never runs
    /// its loop: a test calls the steps `run` takes, in `run`'s order, and
    /// can act between two of them as another thread would.
    struct Rig {
        task: WindowTask,
        wake: Arc<WakeSlot>,
        session_id: WindowSessionId,
        /// Holds the receiver of the commands the task sends the host.
        control: crate::event::ControlChannelsTx,
        /// The window channel's only sender; `None` once a test dropped it.
        events: Option<crate::event::WindowEventTx>,
        /// Dropped last: the container spawns on it.
        _runtime: tokio::runtime::Runtime,
    }

    impl Rig {
        fn new() -> Self {
            Self::with_profile(LatencyProfile::default())
        }

        fn with_profile(latency_profile: LatencyProfile) -> Self {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("test runtime");
            let wake = WakeSlot::new();
            let container = ViewContainer::new(
                Box::new(|| {
                    Box::new(crate::component::Empty) as Box<dyn crate::component::AnyView>
                }),
                runtime.handle().clone(),
                Arc::clone(&wake),
            );
            let (events, event_rx) = crate::event::create_window_channel(
                Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>
            );
            let (control, _control_rx) = crate::event::create_control_channels(Arc::new(NoWaker));
            let id = WindowId::next();
            let session_id = WindowSessionId::next();
            #[cfg(feature = "metrics")]
            let timings = Arc::new(crate::metrics::WindowTimings::new(
                session_id,
                PERIOD,
                crate::metrics::DEFAULT_FRAME_TIMINGS_CAPACITY,
            ));
            #[cfg(feature = "metrics")]
            let render_timings = RenderTimings::observing(Arc::clone(&timings));
            #[cfg(not(feature = "metrics"))]
            let render_timings = RenderTimings::default();
            let render_thread =
                RenderThread::spawn_with(NoPresenter, id, Arc::clone(&wake), render_timings);
            let task = WindowTask::from_parts(WindowTaskParts {
                session_id,
                host_calls: HostCallCell::counting(id).0,
                render_thread,
                container,
                event_rx,
                wake: Arc::clone(&wake),
                link: Box::new(NoLink),
                clock: Arc::new(kui_frame::SystemClock),
                period: PERIOD,
                command_tx: control.command_tx.clone(),
                size: Size::new(400.0, 300.0),
                latency_profile,
                os_activity: Arc::default(),
                first_frame_on_visible: false,
                #[cfg(feature = "metrics")]
                timings,
            });
            Self {
                task,
                wake,
                session_id,
                control,
                events: Some(events),
                _runtime: runtime,
            }
        }

        /// What `run` does with the feedback and the wake bits stored
        /// before an iteration, up to the scheduler's decision.
        fn iterate(&mut self, now: Instant) {
            self.task.observe_presented();
            let at_sample = self.wake.pending();
            self.task.observe_wake(
                now,
                LoopSample {
                    parked: true,
                    at_sample,
                },
            );
            self.task.observe_retry(now);
        }

        /// Whether the task has asked for a retry frame since the last
        /// call: the frame step's next run would publish one.
        fn take_retry(&mut self) -> bool {
            std::mem::take(&mut self.task.step.retry_pending)
        }

        /// The native periods the task has reported to the host for its
        /// window since the last call, in order.
        fn native_period_reports(&mut self) -> Vec<Duration> {
            let mut reports = Vec::new();
            while let Some(command) = self.control.command_rx.try_next() {
                if let crate::event::AppCommand::NativePeriodChanged {
                    session_id,
                    native_period,
                } = command
                {
                    assert_eq!(session_id, self.session_id, "the task names its window");
                    reports.push(native_period);
                }
            }
            reports
        }
    }

    /// The host channel's waker: no host drains it, the test does.
    struct NoWaker;

    impl crate::event::wake_queue::HostWaker for NoWaker {
        fn wake(&self) -> Result<(), crate::event::wake_queue::HostClosed> {
            Ok(())
        }
    }

    /// Never reached: the rig publishes no frame. Its outcome would carry
    /// no present-return instant, so it would store no presented feedback
    /// beside the test's.
    struct NoPresenter;

    impl super::super::render_thread::PresentFrame for NoPresenter {
        fn present_frame(
            &mut self,
            _snapshot: &mut crate::render::FrameSnapshot,
        ) -> crate::graphics::SurfaceFrameOutcome {
            crate::graphics::SurfaceFrameOutcome::for_test(
                crate::graphics::SurfaceFrameStatus::Submitted,
            )
        }
    }

    struct NoLink;

    impl LinkControl for NoLink {
        fn start(&self) {}

        fn stop(&self) {}

        fn arm_deadline(&self, _at: Instant) {}

        fn disarm_deadline(&self) {}

        fn set_period(&self, _period: Duration) {}
    }

    /// H-3: the render thread stores a present before it signals the next
    /// frame's failure, and that present ends the failure run before the
    /// failure is counted, also when the store and the signal land inside
    /// the iteration's take of the wake bits, just before the bits are
    /// drained. The failure then opens a new run and is retried at once.
    /// Counted in the old run, it would owe its retry a native period
    /// later, and the present taken on the wake for it would end that run
    /// and drop the retry: an idle window would keep the failed frame off
    /// the screen. Only a take of the presented feedback after the take of
    /// the bits is sure to see that store.
    #[test]
    fn a_present_stored_before_a_failure_ends_the_run_before_the_failure_counts() {
        let mut rig = Rig::new();
        let start = Instant::now();
        rig.wake.signal(WakeReason::RETRY);
        rig.iterate(start);
        assert!(rig.take_retry(), "a run's first failure is retried at once");
        // The retry presents, and the next frame fails: the render thread
        // stores the present and signals the failure while the iteration
        // takes the wake bits.
        let now = start + PERIOD;
        rig.wake.before_next_take(move |wake| {
            wake.presented(kui_frame::Presented {
                frame_id: 1,
                at: now,
                exact: false,
                render_cost: None,
            });
            wake.signal(WakeReason::RETRY);
        });
        rig.iterate(now);
        assert!(
            rig.take_retry(),
            "a failure after a present is the first of a new run"
        );
        assert_eq!(rig.task.retry.due(), None, "nothing else is owed");
    }

    /// A covered window owes no retry for its first frame either: the
    /// render thread signals one for an occluded skip before the first
    /// present, and a task that knows the window is occluded drops it. The
    /// exposure frame repaints.
    #[test]
    fn a_covered_window_owes_no_first_frame_retry() {
        let mut rig = Rig::new();
        rig.task.set_activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        });
        rig.wake.signal(WakeReason::RETRY);
        rig.iterate(Instant::now());
        assert!(!rig.take_retry(), "no re-produce is owed");
        assert_eq!(rig.task.retry.due(), None, "nor armed");
    }

    /// S-05: the link's ticks carry the display's native period, and the
    /// task tells the host when it moves (a mode change on the same
    /// display, which winit reports with no event), once per change. The
    /// first tick only sets the reference: the host read the display when
    /// it created the window. The link's cadence is not the display's: an
    /// underclocked link ticks every other native period, and reports
    /// nothing.
    #[test]
    fn link_ticks_report_each_native_period_change_to_the_host_once() {
        let mut rig = Rig::new();
        let t120 = Duration::from_nanos(8_333_333);
        let t60 = Duration::from_nanos(16_666_666);
        let mut now = Instant::now();
        for (period, native_period) in [
            (t120, t120),
            (t60, t120),
            (t120, t120),
            (t60, t60),
            (t60, t60),
            (t120, t120),
        ] {
            now += period;
            rig.wake.tick(kui_frame::LinkTick {
                timestamp: now,
                target: now + period,
                period,
                native_period,
            });
            rig.iterate(now);
        }
        assert_eq!(rig.native_period_reports(), [t60, t120]);
    }

    /// S-05: the host's command queue is bounded and shared by every
    /// window, so a mode change can reach the link while it is full. The
    /// refused report is sent again on the link's next tick, once the host
    /// has drained, and only then.
    #[test]
    fn a_native_period_report_a_full_host_queue_refused_is_sent_on_the_next_tick() {
        let mut rig = Rig::new();
        let t120 = Duration::from_nanos(8_333_333);
        let t60 = Duration::from_nanos(16_666_666);
        let mut now = Instant::now();
        let mut tick = |rig: &mut Rig, native_period| {
            now += native_period;
            rig.wake.tick(kui_frame::LinkTick {
                timestamp: now,
                target: now + native_period,
                period: native_period,
                native_period,
            });
            rig.iterate(now);
        };
        tick(&mut rig, t120);
        let filled = (0..=crate::event::channel::COMMAND_CHANNEL_CAPACITY).any(|_| {
            rig.control
                .command_tx
                .send(crate::event::AppCommand::UpdateSessionState {
                    session_id: rig.session_id,
                    active_scene_id: None,
                })
                == Err(crate::event::wake_queue::HostSendError::Full)
        });
        assert!(filled, "the host's queue is full");
        tick(&mut rig, t60);
        assert!(
            rig.native_period_reports().is_empty(),
            "the full queue refused the report"
        );
        tick(&mut rig, t60);
        assert_eq!(rig.native_period_reports(), [t60], "the next tick sent it");
        tick(&mut rig, t60);
        assert!(rig.native_period_reports().is_empty(), "and only that one");
    }

    /// The window channel's `EVENT` bits are taken at the top of an
    /// iteration, before its event batch drains the channel. A batch that
    /// reaches its budget wakes the next iteration for what it left: events
    /// still queued are drained there, and so is a disconnect behind the
    /// last event it drained, whose bit the top of this iteration took. A
    /// closed channel never leaves the loop parked with no bit set. A batch
    /// that drained an open channel to empty wakes nothing: the batch itself
    /// adds no iteration with nothing to handle.
    #[test]
    fn a_batch_that_reaches_its_budget_wakes_the_next_iteration_for_what_it_left() {
        let profile = LatencyProfile::LowLatency;
        let budget = profile.max_events_per_frame();
        assert!(
            budget < crate::event::channel::WINDOW_EVENT_CHANNEL_CAPACITY,
            "the channel holds one budget and more"
        );
        for (queued, close, wakes) in [
            (budget + 1, false, true),
            (budget, true, true),
            (budget, false, false),
        ] {
            let mut rig = Rig::with_profile(profile);
            let events = rig.events.take().expect("the rig's sender");
            for _ in 0..queued {
                events.send(WindowEvent::RedrawRequested).expect("admitted");
            }
            if close {
                drop(events);
            } else {
                rig.events = Some(events);
            }
            // What `run` does at the top of an iteration, then its batch.
            assert!(rig.wake.take_channels().contains(WakeReason::EVENT));
            let first = rig.task.event_rx.try_recv().expect("an event is queued");
            rig.task.process_event_batch(first, Instant::now());
            assert_eq!(
                rig.wake.pending().contains(WakeReason::EVENT),
                wakes,
                "{queued} events queued, closed: {close}: whether the batch wakes the next iteration"
            );
            let next = rig.task.event_rx.try_recv();
            if close {
                assert_eq!(
                    next.err(),
                    Some(TryRecvError::Disconnected),
                    "the next iteration meets the disconnect and ends the loop"
                );
            } else if wakes {
                assert!(next.is_ok(), "the next iteration drains what was left");
            } else {
                assert_eq!(
                    next.err(),
                    Some(TryRecvError::Empty),
                    "the batch left nothing to wake for"
                );
            }
        }
    }

    /// H-5: the loop keeps an event batch's storage for the next batch, so
    /// a batch that fits in it allocates nothing.
    #[test]
    fn an_event_batch_drains_into_the_last_batch_storage() {
        fn batch(rig: &mut Rig) {
            let events = rig.events.as_ref().expect("the rig's sender");
            for _ in 0..2 {
                // Not coalesced: both reach the batch's storage.
                events
                    .send(WindowEvent::Occluded { occluded: false })
                    .expect("admitted");
            }
            assert!(rig.wake.take_channels().contains(WakeReason::EVENT));
            let first = rig.task.event_rx.try_recv().expect("an event is queued");
            rig.task.process_event_batch(first, Instant::now());
        }
        let mut rig = Rig::new();
        batch(&mut rig);
        let kept = (
            rig.task.event_batch.as_ptr(),
            rig.task.event_batch.capacity(),
        );
        assert!(kept.1 >= 2, "the batch's storage is kept for the next one");
        batch(&mut rig);
        assert_eq!(
            (
                rig.task.event_batch.as_ptr(),
                rig.task.event_batch.capacity()
            ),
            kept,
            "the next batch drained into the same storage"
        );
    }

    #[test]
    fn only_a_wait_inside_the_frames_own_slot_is_a_latch_wait() {
        let begin = Instant::now();
        let info = kui_frame::FrameInfo {
            slot: kui_frame::SlotIndex(4),
            begin,
            now: begin + Duration::from_millis(6),
            target: begin + Duration::from_micros(8_333),
            deadline: begin + Duration::from_millis(8),
            period: Duration::from_micros(8_333),
            native_period: Duration::from_micros(8_333),
            kind: kui_frame::FrameKind::Input,
        };
        let latch = begin + Duration::from_millis(6);
        assert!(waited_inside_slot(&info, Some(latch)), "a wait for L(k)");
        assert!(
            !waited_inside_slot(&info, Some(begin)),
            "a wait for the slot's start"
        );
        assert!(
            !waited_inside_slot(&info, Some(begin + Duration::from_millis(7))),
            "a wait cut short: the frame came first"
        );
        assert!(!waited_inside_slot(&info, None));
    }
}
