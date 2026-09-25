//! Per-window async task for event handling and frame production.
//!
//! This module provides [`WindowTask`], which runs on a tokio task and owns
//! the component tree, layout, input, and primitive recording for a window.
//! It does *not* own the GPU surface: that lives on a dedicated per-window
//! render thread (see [`render_thread`](super::render_thread)). The main
//! winit thread stays free for event routing only.
//!
//! # Architecture: UI thread produces, render thread submits presents
//!
//! ```text
//! UI thread (this WindowTask, tokio)        Render thread (owns Compositor)
//! ──────────────────────────────────        ───────────────────────────────
//! events → update container state           loop:
//! loop:                                        wait_for_snapshot() ← parks
//!   drain events, fire registrations           (apply resize/mode/damage)
//!   apply_pending_geometry (UI half)           composite + Queue::present
//!                                                (later acquire supplies pacing)
//!   rebuild → layout                           on_frame_submitted (damage)
//!   record primitives → FrameSnapshot
//!   mailbox.publish(snapshot) ──────────────▶ latest-wins single-slot mailbox
//!   needs_render = false; loop                 (drop-old backpressure)
//! ```
//!
//! Key properties:
//! - The UI thread never blocks on GPU/vsync — it hands off a frame and
//!   loops. A slow present cannot stall event handling or the next frame's
//!   layout.
//! - Latest-wins: if the UI outruns the render thread, only the newest
//!   snapshot survives; vsync paces the render thread.
//! - Idle = both threads parked (UI on its event/deadline `select!`, render on
//!   the mailbox), zero CPU.
//! - Frame cadence is still vsync — it just lives on the render thread now.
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

use tokio_util::sync::CancellationToken;
use winit::window::Window;

use wgpu::PresentMode;

use crate::component::InputEvent;
use crate::damage::FullDamageReason;
use crate::event::{AppCommandTx, CoalescedWindowEventDrain, WindowEvent, WindowEventRx};
use crate::frame::{ActivityState, Lane};
use crate::graphics::{Compositor, WindowSurface, select_present_mode};
use crate::layout::Size;
use crate::metrics::metrics;
use crate::render::PendingWindowGeometry;
use crate::scheduler::frame_info_at;
use crate::text::DefaultFontFamily;
use crate::view_host::ViewContainer;
use crate::window::{LatencyProfile, WindowId, WindowSessionId};

use super::render_thread::{RenderThread, RenderTimings};

/// Configuration for creating a [`WindowTask`].
///
/// Groups all the parameters needed to create a window task,
/// making the API cleaner and more maintainable.
pub struct WindowTaskConfig {
    /// The window's unique identifier.
    pub id: WindowId,
    /// The app-facing session id.
    pub session_id: WindowSessionId,
    /// Window handle for cursor updates.
    pub window: Arc<Window>,
    /// GPU surface (created on main thread, ownership transferred).
    pub surface: WindowSurface,
    /// View container with the view factory.
    pub container: ViewContainer,
    /// Receiver for events from main thread.
    pub event_rx: WindowEventRx,
    /// The window's wake slot: the scheduler binding and the render thread
    /// signal it.
    pub wake: Arc<super::wake::WakeSlot>,
    /// Sender for main-thread commands.
    pub command_tx: AppCommandTx,
    /// Initial window size.
    pub size: Size,
    /// Default font family for all text.
    pub default_font_family: Option<String>,
    /// Latency/event-drain policy for this window.
    pub latency_profile: LatencyProfile,
    /// Monitor-derived display refresh interval at creation, seeding the
    /// produce-loop rate cap (audit C3). `None` when the window has no
    /// current monitor (or it reports no refresh rate) — the cap then
    /// starts at the 120 Hz default until `FrameIntervalChanged`
    /// corrects it. Without this seed, a never-moved window on a 60 Hz
    /// display produced ~2x frames forever, half dropped at the mailbox
    /// (`FrameIntervalChanged` fires only from move / scale changes).
    pub frame_interval: Option<Duration>,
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

/// Async task that produces frames for one window.
///
/// Each window gets its own `WindowTask` running on the tokio runtime.
/// Events are processed immediately to update state; each frame's primitives
/// are recorded into an owned [`FrameSnapshot`][crate::render::FrameSnapshot]
/// and published to the window's render thread, which presents at vsync. The
/// UI thread never blocks on the GPU.
///
/// # Ownership
///
/// The task owns a [`FrameStep`](super::frame_step::FrameStep), which owns:
/// - [`RenderThread`]: the producer handle to the render thread (which owns
///   the GPU `WindowSurface`, swap chain, renderer, and damage state).
/// - `ViewContainer`: component tree, reconciler, overlay manager.
///
/// # Lifecycle
///
/// 1. Created by main thread during `create_window()`.
/// 2. `WindowSurface` created on main thread (macOS requirement).
/// 3. The surface is wrapped in a `Compositor` and moved onto the render
///    thread in `WindowTask::new`; the task is then moved to tokio via
///    `runtime.spawn_supervised(...)`.
/// 4. Task runs until the event channel closes or shutdown is cancelled.
/// 5. On exit the render thread is shut down and joined; all resources drop.
pub struct WindowTask {
    /// One production step: container, render thread and staged frame state.
    step: super::frame_step::FrameStep,

    /// Present modes the surface advertised at creation (captured before the
    /// compositor moved to the render thread). The UI thread reads these to
    /// re-derive the present mode on `DisplayCapsChanged`; the change then
    /// rides the next snapshot to the render thread.
    available_present_modes: Vec<PresentMode>,

    /// Receiver for events from the main thread.
    event_rx: WindowEventRx,

    /// The window's wake slot: the scheduler binding and the render thread
    /// signal it.
    wake: Arc<super::wake::WakeSlot>,

    /// Whether we need to render (state changed since last render).
    needs_render: bool,

    /// `true` while the OS has marked the window as occluded (covered by
    /// other windows, off-screen, or minimized). While occluded the
    /// render loop suspends — `surface.get_current_texture()` returns
    /// `Outdated` / `Occluded` for every frame submitted to an invisible
    /// window, which used to spin the loop at thousands of frames per
    /// second through the `request_redraw → Skipped → request_redraw`
    /// rebound. We resume rendering when winit reports the window has
    /// become visible again via [`WindowEvent::Occluded`] `{occluded: false}`.
    is_occluded: bool,

    /// Latency/event-drain policy for this window.
    latency_profile: LatencyProfile,

    /// Whether this window requested low-latency present mode.
    ///
    /// Mirrors `latency_profile.low_latency_present_mode()` at construction
    /// and is used by `DisplayCapsChanged` handling to re-derive the correct
    /// present mode when the window crosses onto a monitor with different
    /// VRR / ProMotion capabilities.
    low_latency: bool,

    /// Set when a `MouseMoved` arrived since the last produced frame. Lets
    /// the produce-loop rate cap (`may_render` / `produce_wake`) treat fresh
    /// pointer input as on-demand — bypassing the cap so crosshair / drag
    /// latency stays minimal. Cleared when `run_step` publishes a frame.
    fresh_pointer_input: bool,
    /// Instant the most recent frame was produced (published to the render
    /// thread). Together with `frame_interval` this rate-caps the produce
    /// loop to the display refresh (see [`may_render`] / [`produce_wake`]).
    ///
    /// Under `Immediate` / `Mailbox` present (the `LowLatency120Hz` profile)
    /// the render thread no longer vsync-gates the producer, so without this
    /// cap the loop free-runs — measured ~2000+ produced fps with ~95% of
    /// frames dropped unpresented at the latest-wins mailbox.
    last_frame_at: Instant,
    /// Display refresh interval used as the produce-loop rate cap. Seeded to a
    /// 120 Hz default and refreshed from the monitor on `FrameIntervalChanged`.
    ///
    /// This is the monitor's *nominal* refresh — a fixed hardware constant —
    /// NOT a measured present-to-present duration. Capping to it therefore
    /// cannot reintroduce the old self-reinforcing `frame_interval` feedback
    /// loop (a slow frame can never ratchet the cap, because the cap is never
    /// derived from frame timing). See the `run` doc comment.
    frame_interval: Duration,
    /// Origin of the synthesized slot grid the V0 loop hands `FrameStep`
    /// (`synthesized_produce`), until the link-driven loop lands.
    slot_epoch: Instant,
    /// Keeps this window's FrameTimings discoverable through
    /// `kui::metrics::window_timings` for the window's lifetime. Dropping it
    /// unregisters the window. The render thread holds its own `Arc`.
    #[cfg(feature = "metrics")]
    _timings_registration: crate::metrics::WindowTimingsRegistration,
    /// This window's FrameTimings hub (ring, link-slot accountant,
    /// input-latency histograms), shared with the render thread.
    #[cfg(feature = "metrics")]
    timings: Arc<crate::metrics::WindowTimings>,

    /// Receiver for devtools commands injected by the debug socket server.
    /// Attached after construction via [`attach_devtools`] (only when the
    /// `devtools` feature is on); `None` until the event loop wires it up.
    /// Each request executes against the live [`ViewContainer`] and replies on
    /// its bundled `oneshot`.
    ///
    /// The field is present in both feature states so the `select!` arm parses
    /// identically; with `devtools` off the receiver type is uninhabited and
    /// the channel can never yield a request.
    devtools_rx: Option<DevtoolsRequestRx>,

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
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration containing all required parameters
    pub fn new(config: WindowTaskConfig) -> Self {
        #[cfg(feature = "devtools")]
        let screenshot_gpu = config.screenshot_gpu;
        let WindowTaskConfig {
            id,
            session_id,
            window,
            surface,
            mut container,
            event_rx,
            wake,
            command_tx,
            size,
            default_font_family,
            latency_profile,
            frame_interval,
            ..
        } = config;

        // Inject the TextMeasurer into the environment for text layout
        let text_measurer = surface.text_measurer();
        container.environment_mut().insert(text_measurer.clone());

        // Inject the default font family if set
        if let Some(family) = default_font_family {
            container
                .environment_mut()
                .insert(DefaultFontFamily::new(family));
        }

        let low_latency = latency_profile.low_latency_present_mode();
        let frame_interval = initial_frame_interval(frame_interval);

        let compositor = Compositor::new(surface, size, text_measurer);
        // Capture the surface's advertised present modes before the
        // compositor moves to the render thread — the UI thread can no
        // longer query the surface once it has crossed the boundary.
        let available_present_modes = compositor.available_present_modes().to_vec();
        // Move the compositor to its dedicated render thread. Surface
        // creation already happened on the main thread; this is the single
        // hand-off across the thread boundary. The wake slot lets the
        // render thread request a re-produce after a transiently skipped
        // present (the skipped frame's content would otherwise be lost
        // until an unrelated event); its `RETRY` bit tags that wake so the
        // retry frame always has demand (audit C4+C6).
        #[cfg(feature = "metrics")]
        let timings = Arc::new(crate::metrics::WindowTimings::new(
            session_id,
            frame_interval,
            crate::metrics::DEFAULT_FRAME_TIMINGS_CAPACITY,
        ));
        #[cfg(feature = "metrics")]
        let render_timings = RenderTimings::observing(Arc::clone(&timings));
        #[cfg(not(feature = "metrics"))]
        let render_timings = RenderTimings::default();
        let render_thread = RenderThread::spawn(compositor, id, Arc::clone(&wake), render_timings);
        let step = super::frame_step::FrameStep::new(super::frame_step::FrameStepParts {
            id,
            session_id,
            host: window,
            render_thread,
            container,
            command_tx,
            size,
            clock: Arc::new(kui_frame::SystemClock),
            #[cfg(feature = "metrics")]
            timings: Arc::clone(&timings),
        });

        Self {
            step,
            available_present_modes,
            event_rx,
            wake,
            needs_render: true, // Render initial frame
            is_occluded: false,
            latency_profile,
            low_latency,
            fresh_pointer_input: false,
            // Produce-loop rate cap, seeded from the creation monitor
            // (audit C3); 120 Hz default only when the monitor is unknown,
            // until `FrameIntervalChanged` reports the real refresh.
            // `last_frame_at` is reset by the initial `run_step` in `run`
            // before the loop body first consults it.
            frame_interval,
            slot_epoch: Instant::now(),
            last_frame_at: Instant::now(),
            #[cfg(feature = "metrics")]
            _timings_registration: crate::metrics::register_window_timings(&timings),
            #[cfg(feature = "metrics")]
            timings,
            devtools_rx: None,
            #[cfg(feature = "devtools")]
            screenshot_gpu,
            #[cfg(feature = "devtools")]
            screenshotter: None,
        }
    }

    /// Attach a devtools command receiver after construction. The event loop
    /// calls this once the debug socket server is wired up; until then the
    /// select-loop arm parks on a never-ready future. Prefer this over
    /// threading a constructor parameter to keep the construction site stable.
    #[cfg(feature = "devtools")]
    pub(crate) fn attach_devtools(&mut self, rx: crate::devtools::DevtoolsRequestRx) {
        self.devtools_rx = Some(rx);
    }

    /// Execute one devtools request against the live container and reply on
    /// its bundled `oneshot`. With the `devtools` feature off the request type
    /// is uninhabited, so the `match` has no reachable arms and the call is
    /// never made — the method exists only to keep the `select!` arm valid in
    /// both feature states.
    fn handle_devtools_request(&mut self, request: DevtoolsRequest) {
        #[cfg(feature = "devtools")]
        {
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
                            Arc::clone(&gpu.device),
                            Arc::clone(&gpu.queue),
                            Arc::clone(&gpu.text_system),
                            &gpu.shader_registry,
                        ));
                    }
                    // Reading the current frame off the present cycle is
                    // desync-safe: `render_recorded()` clears only per-element
                    // paint flags, while the authoritative marks live in the
                    // dirty_registry (re-drained by the next real rebuild) and
                    // the damage differ's `previous` is owned by the render
                    // thread, which never sees this unpublished snapshot. The
                    // single-threaded select! loop also forbids interleaving
                    // with a real `FrameStep::run`.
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
        #[cfg(not(feature = "devtools"))]
        {
            // `request` is uninhabited; silence the unused binding and prove
            // unreachability to the compiler.
            match request {}
        }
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

    /// Runs the window task until the channel closes.
    ///
    /// Each iteration:
    /// 1. Block on whichever fires first: shutdown, an input event, a
    ///    `WakeSlot` signal, or the next registration deadline.
    /// 2. Apply updates from the woken branch.
    /// 3. If `needs_render` (and not occluded, and not rate-capped), run
    ///    `run_step()`, whose [`FrameStep::run`](super::frame_step::FrameStep::run)
    ///    records a [`FrameSnapshot`][crate::render::FrameSnapshot] and
    ///    *publishes* it to the render thread, then returns immediately — no
    ///    GPU work, no vsync wait on this thread.
    ///
    /// Pacing has two layers:
    /// - On the render thread, `Fifo` present blocks on vsync. When the window
    ///   uses `Fifo`, that block is what gates cadence.
    /// - On the UI thread, a produce-loop rate cap (`may_render` /
    ///   `produce_wake`, keyed on `last_frame_at` + `frame_interval`) limits
    ///   production to roughly the display refresh. This matters under the
    ///   `LowLatency120Hz` profile, which selects `Immediate` / `Mailbox`:
    ///   present no longer blocks, so without the cap a registration firing
    ///   every slot (animation / replay) spins the producer at thousands of
    ///   fps, all but ~one-per-refresh dropped at the latest-wins mailbox.
    ///   Fresh pointer input bypasses the cap so crosshair / drag latency
    ///   stays on-demand.
    ///   When idle the loop parks on its `select!` — zero CPU.
    ///
    /// Crucially, `frame_interval` is the monitor's *nominal* refresh (seeded
    /// from `FrameIntervalChanged`), a fixed hardware constant — NOT a measured
    /// present-to-present duration. The previous single-thread design measured
    /// `frame_interval` from actual frame timing and fed it back into the same
    /// `frame_interval`, a self-reinforcing loop where one slow startup frame
    /// ratcheted the cadence to a 32 ms ceiling (`MAX_FRAME_INTERVAL`) and
    /// locked the app at 30 FPS forever. Because the cap here is never derived
    /// from frame timing, a slow frame can never ratchet it — that feedback
    /// path stays gone.
    ///
    /// The task exits when the event channel closes (window closed) or the
    /// app runtime is shutting down; it then shuts down and joins the render
    /// thread.
    ///
    /// Wrapped in a `"window"` tracing span so every log line emitted on
    /// behalf of this window — including from view callbacks rebuilt
    /// inside `process_event_batch` — automatically carries
    /// `window_id` as a field. This is the canonical answer to
    /// "which window did that come from" in the release log.
    pub async fn run(mut self, shutdown: CancellationToken) {
        // Initial render so the first frame is on screen as soon as
        // possible — establishes the swap chain and damage baseline.
        self.run_step(true);

        loop {
            // Sleep target: the scheduler's next wake. If a frame
            // registration is due at a known future instant, wake then.
            // If `needs_render` is set, fall through immediately (zero
            // sleep) so the loop iterates and renders. If nothing is
            // pending, block on the event channel and the wake slot
            // indefinitely — zero CPU when idle.
            // Compute the wake target through the produce-loop rate cap.
            // `next_due_at` is queried only when idle (preserving the original
            // fast path). `produce_wake` returns `None` to fall through and
            // render immediately, or a sleep duration that paces the producer
            // to `frame_interval` — fresh pointer input bypasses the cap.
            let now = Instant::now();
            let next_due_at = if self.needs_render {
                None
            } else {
                self.step.container.scheduler().next_wake()
            };
            let ticker_wake = produce_wake(
                now,
                self.needs_render,
                self.fresh_pointer_input,
                self.last_frame_at,
                self.frame_interval,
                next_due_at,
            );

            // Event-channel wakes are input frames (ADR-029; loop-input
            // re-homes the input rule). Redraw and sleep wakes produce only
            // when something fired or a rider is pending.
            let mut woke_for_input = false;
            tokio::select! {
                _ = shutdown.cancelled() => {
                    break;
                }
                event = self.event_rx.recv() => {
                    match event {
                        Some(event) => {
                            self.process_event_batch(event);
                            woke_for_input = true;
                        }
                        None => {
                            // Channel closed - window is closing
                            break;
                        }
                    }
                }
                () = self.wake.wait() => {
                    self.absorb_wake();
                }
                _ = tokio::time::sleep(ticker_wake.unwrap_or(Duration::ZERO)),
                    if ticker_wake.is_some() => {
                    }
                // Devtools command channel. The arm is always present so the
                // `select!` macro parses identically in both feature states
                // (this tokio version does not accept `#[cfg]` on an arm).
                // When the `devtools` feature is off, `recv_devtools` parks on
                // a never-ready future, so this branch can never fire.
                Some(request) = recv_devtools(&mut self.devtools_rx) => {
                    self.handle_devtools_request(request);
                    // Injected input may change the view without a registry
                    // mark: request a Rebuild frame. A lane request is demand.
                    self.needs_render = true;
                    self.step.container.scheduler().request_frame(Lane::Rebuild);
                }
            }

            // One wall-clock sample serves both post-wake checks below —
            // the became-due registration check and the producer rate cap
            // (audit J11b: this path sampled `Instant::now()` twice).
            let now = Instant::now();

            // If a registration became due during the wait, mark
            // needs_render so the next render produces the `fire` call that
            // actually fires them.
            #[cfg(feature = "metrics")]
            let mut became_due_at = None;
            if !self.needs_render
                && let Some(due) = self.step.container.scheduler().next_wake()
                && now >= due
            {
                self.needs_render = true;
                #[cfg(feature = "metrics")]
                {
                    became_due_at = Some(due);
                }
            }
            // KUI v2 V0 link-slot accounting (write-only): the demand that
            // caused this wake, then the wake.
            #[cfg(feature = "metrics")]
            {
                let demand = WakeDemand {
                    became_due_at,
                    content_pending: self.frame_content_pending_now(),
                    is_occluded: self.is_occluded,
                };
                record_producer_wake(&self.timings, &mut self.step.pending_input, now, demand);
            }

            // Skip the render pipeline while the window is occluded. The
            // OS will not present any frame we submit, and
            // `get_current_texture` returns `Outdated` / `Occluded` so the
            // post-frame `request_redraw` would rebound and spin the
            // loop. We keep `needs_render` set so the next un-occlude
            // event still fires a render with all accumulated state.
            // Produce a frame only when due AND not rate-capped. Fresh pointer
            // input bypasses the cap (crosshair stays on-demand); otherwise the
            // producer runs at most once per `frame_interval`. A rate-capped
            // frame leaves `needs_render` set, so the next `produce_wake` sleeps
            // out the remaining interval instead of spinning.
            let may_render_now = may_render(
                now,
                self.last_frame_at,
                self.frame_interval,
                self.fresh_pointer_input,
            );
            if self.needs_render && !self.is_occluded && may_render_now {
                self.run_step(woke_for_input);
            }
        }

        // Window is closing: shut the mailbox so the render thread's
        // `wait_for_snapshot` returns `None`, then join it. A brief blocking
        // join at teardown is acceptable. Idempotent — `RenderThread::drop`
        // is a safety net if we ever exit `run` by some other path.
        self.step.shutdown();
    }

    /// V0 produce loop → FrameStep bridge (deleted in Task 12). It keeps the
    /// V0 semantics: an input wake forces the frame, `last_frame_at` is the
    /// publish instant (or the skip instant), and only a produced frame
    /// clears the pointer bypass.
    fn run_step(&mut self, woke_for_input: bool) {
        let now = Instant::now();
        if woke_for_input {
            self.step.note_input_wake();
        }
        let produce = synthesized_produce(now, self.frame_interval, self.slot_epoch);
        match self.step.run(&produce, now) {
            super::frame_step::StepOutcome::Published { ui } => {
                self.last_frame_at = now + ui;
                self.fresh_pointer_input = false;
            }
            super::frame_step::StepOutcome::Clean => self.last_frame_at = now,
        }
        self.needs_render = false;
    }

    /// Process one event and a bounded number of queued events.
    fn process_event_batch(&mut self, first_event: WindowEvent) {
        let mut drain = CoalescedWindowEventDrain::new();
        drain.push(first_event);

        let max_events = self.latency_profile.max_events_per_frame().max(1);
        let mut drained = 1;
        while drained < max_events {
            match self.event_rx.try_recv() {
                Ok(event) => {
                    drain.push(event);
                    drained += 1;
                }
                Err(_) => break,
            }
        }

        let (events, stats): (Vec<WindowEvent>, crate::event::EventDrainStats) = drain.finish();
        metrics().record_event_drain(
            stats.input_events as u64,
            stats.output_events as u64,
            stats.coalesced_events as u64,
        );

        for event in events {
            self.process_event(event);
        }

        self.absorb_wake();
    }

    /// Fold pending wake reasons into the produce loop's flags. Any reason
    /// requests a frame; `RETRY` also tags it as a present retry, which the
    /// clean-frame check must not skip.
    fn absorb_wake(&mut self) {
        let reasons = self.wake.take();
        if !reasons.is_empty() {
            self.needs_render = true;
        }
        if reasons.contains(super::wake::WakeReason::RETRY) {
            self.step.retry_pending = true;
        }
    }

    /// Processes a single event, updating state without rendering.
    ///
    /// Events are processed immediately to update internal state.
    /// Rendering is deferred to the fixed-rate render loop.
    #[allow(clippy::too_many_lines)]
    fn process_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized { geometry } => {
                // Just track the resize, don't apply yet. Multiple resizes
                // coalesce to the last one; it rides the next snapshot, and
                // the render thread's `resize` forces full damage for the
                // new viewport — so no UI-side damage marking here.
                self.step.scale_factor = geometry.scale_factor;
                self.step.pending_geometry = Some(PendingWindowGeometry::new(
                    geometry,
                    FullDamageReason::Resize,
                ));
                self.needs_render = true;
            }

            WindowEvent::ScaleFactorChanged { geometry } => {
                self.step.scale_factor = geometry.scale_factor;
                self.step.pending_geometry = Some(PendingWindowGeometry::new(
                    geometry,
                    FullDamageReason::ScaleFactor,
                ));
                self.needs_render = true;
            }

            WindowEvent::RedrawRequested => {
                self.needs_render = true;
            }

            WindowEvent::Occluded { occluded } => {
                if self.is_occluded == occluded {
                    return;
                }
                self.is_occluded = occluded;
                self.step.activity.occluded = occluded;
                if occluded {
                } else {
                    // Force a render on the next loop iteration: the
                    // tree may have changed while we were suspended, and
                    // even if it didn't, the swap chain back buffer is
                    // stale and the OS expects fresh content. Stage full
                    // damage to ride the next snapshot — the render thread
                    // marks the whole viewport before compositing.
                    self.step.pending_full_damage = Some(FullDamageReason::InitialFrame);
                    self.needs_render = true;
                    self.step.host.request_redraw();
                }
            }

            WindowEvent::ThemeChanged { scheme } => {
                if self.step.container.set_system_color_scheme(scheme) {
                    self.needs_render = true;
                }
            }

            WindowEvent::FrameIntervalChanged { interval } => {
                // The window moved onto a monitor with a different refresh
                // rate (or the scale factor implied a monitor change).
                // Re-seed the scheduler's animation-frame interval so
                // tickers and animation timing track the new display. This
                // is a scheduling hint only — frame pacing still comes
                // from the GPU vsync block in `surface.present()`. No
                // render is needed for the hint update alone.
                self.step.container.set_animation_frame_interval(interval);
                // Also drive the produce-loop rate cap from the monitor's
                // nominal refresh (see `frame_interval` field / `run` doc).
                self.frame_interval = interval;
            }

            WindowEvent::DisplayCapsChanged { safe_for_immediate } => {
                // Window crossed to a monitor with different VRR/ProMotion caps.
                // Re-derive the present mode using the original low_latency intent
                // and the new caps from the present modes the surface advertised
                // at creation, and stage the change to ride the next snapshot.
                let new_mode = select_present_mode(
                    &self.available_present_modes,
                    self.low_latency,
                    safe_for_immediate,
                );
                self.step.pending_present_mode = Some(new_mode);
                // No needs_render, deliberately (audit J11c — verified
                // benign): present mode only affects how a frame is
                // PRESENTED, so this event schedules no wake of its own.
                // The staged mode waits in `pending_present_mode` until
                // the next frame is produced for any other reason and is
                // consumed by that frame (`FrameStep::run` moves it onto
                // the snapshot; the render thread reconfigures the
                // surface before compositing). `pending_present_mode.
                // is_some()` is a clean-frame-gate input, so the frame
                // that carries it cannot be skipped as idle. While the
                // window stays idle no frames are presented at all, so
                // the not-yet-applied mode is unobservable.
            }

            WindowEvent::Input(ref input) => {
                // Note fresh pointer movement so the produce-loop rate cap
                // treats this frame as on-demand (bypass the cap → minimal
                // crosshair / drag latency). Cleared when `run_step`
                // publishes a frame.
                if matches!(input, InputEvent::MouseMoved { .. }) {
                    self.fresh_pointer_input = true;
                }
                // A policy-held registration reports no wake (`next_wake`
                // skips it), so a focus change produces one attempt: Ambient
                // registrations resume, or repaint their rest state
                // (demand-api decision 10).
                if note_window_focus(&mut self.step.activity, input) {
                    self.needs_render = true;
                }

                // Process the input event through the container.
                // Redraws are triggered by:
                // 1. DirtyRegistry when reactive state changes (push-based)
                // 2. ViewContainer's request_redraw() when visual state changes (hover, focus)
                let outcome = self.step.container.handle_input_outcome(input.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    self.step.note_input(
                        input.timestamp().instant,
                        Instant::now(),
                        self.is_occluded,
                    );
                }
                self.step.update_global_focus_snapshot();
                self.step.sync_active_scene_state();

                // Apply cursor changes if needed
                self.step.apply_cursor_if_changed();
            }

            WindowEvent::PointerSignal(ref signal) => {
                let outcome = self
                    .step
                    .container
                    .handle_pointer_signal_input(signal.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    self.step.note_input(
                        signal.timestamp().instant,
                        Instant::now(),
                        self.is_occluded,
                    );
                }
                self.step.update_global_focus_snapshot();
                self.step.sync_active_scene_state();
                self.step.apply_cursor_if_changed();
            }

            WindowEvent::PointerGesture(ref gesture) => {
                let outcome = self
                    .step
                    .container
                    .handle_pointer_gesture_input(gesture.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    self.step.note_input(
                        gesture.timestamp().instant,
                        Instant::now(),
                        self.is_occluded,
                    );
                }
                self.step.update_global_focus_snapshot();
                self.step.sync_active_scene_state();
                self.step.apply_cursor_if_changed();
            }

            WindowEvent::WheelSequence(ref sequence) => {
                let outcome = self
                    .step
                    .container
                    .handle_wheel_sequence_input(sequence.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    self.step.note_input(
                        sequence.timestamp().instant,
                        Instant::now(),
                        self.is_occluded,
                    );
                }
                self.step.update_global_focus_snapshot();
                self.step.sync_active_scene_state();
                self.step.apply_cursor_if_changed();
            }

            // Accessibility requests remain a dedicated data-plane event so
            // they do not masquerade as device input.
            WindowEvent::AccessibilityAction(request) => {
                let result = self.step.container.handle_accessibility_action(&request);
                if result.is_handled() {
                    self.needs_render = true;
                }
                self.step.update_global_focus_snapshot();
                self.step.sync_active_scene_state();
            }
        }
    }

    /// [`frame_content_pending`] on this window's live state. Read-only.
    #[cfg(feature = "metrics")]
    fn frame_content_pending_now(&self) -> bool {
        frame_content_pending(
            self.step.container.scheduler(),
            self.step.container.has_pending_dirty(),
            self.step.retry_pending,
            self.step.pending_geometry.is_some() || self.step.pending_full_damage.is_some(),
        )
    }
}

// ---------------------------------------------------------------------------
// KUI v2 V0 link-slot demand at the producer wake (`metrics`), until the
// link-driven loop replaces the V0 produce loop. Write-only: these helpers
// only record, read no clock, and never feed `needs_render`,
// `last_frame_at`, `may_render` or `produce_wake`.
//
// Demand is ADR-047's "pending content or unprocessed input". It is noted
// where it arises, before the wake it causes:
// - redraw-requesting input, at its dequeue instant (`FrameStep::note_input`);
// - a registration that became due while the loop slept, at its due
//   instant, and pending content, at the wake (`record_producer_wake`);
// - a produced frame whose lanes fired, from the frame's start, under one
//   lock with the produce (`WindowTimings::note_produced_in_slot`, called by
//   `FrameStep::run`).
// An occluded window presents nothing, so its wakes clear demand and the
// input it consumed.
//
// `needs_render` is not demand: the wake arm sets it whether or not anything
// will fire, and counting it read the STATE-13 frozen spinner as about 25%
// missed slots. Demand comes only from lanes that fired (ADR-047 rule 2). A
// registration that is merely registered (paused, parked on a deadline, or
// held by the activity policy) is not demand.
//
// The V0 produce-loop model that measured this accounting's known errors
// (onsets counted anywhere in a slot, lane ends held to the next clean skip,
// one extra miss per late present) was deleted with the extraction of
// `FrameStep`; its readings stay in git history.
// ---------------------------------------------------------------------------

/// Whether the next producer wake will carry content, probed read-only. It
/// is true for any rider (pending marks, staged surface work, a present
/// retry), a pending lane request, or a registration that fires next slot.
/// Nothing is consumed.
///
/// A staged present mode is left out: `DisplayCapsChanged` stages it without
/// a wake (audit J11c), so it would hold demand open with no frame coming.
#[cfg(feature = "metrics")]
fn frame_content_pending(
    scheduler: &crate::scheduler::SchedulerBinding,
    has_pending_dirty: bool,
    present_retry: bool,
    has_staged_surface_work: bool,
) -> bool {
    has_pending_dirty
        || has_staged_surface_work
        || scheduler.has_pending_requests()
        || present_retry
        || scheduler.registration_stats().firing() > 0
}

/// Demand known at a producer wake (see [`record_producer_wake`]).
#[cfg(feature = "metrics")]
#[derive(Clone, Copy)]
struct WakeDemand {
    /// When a registration became due while the loop slept, if `run`'s
    /// became-due check fired on this wake.
    became_due_at: Option<Instant>,
    /// [`frame_content_pending`] at the wake.
    content_pending: bool,
    /// An occluded window presents nothing, so it demands nothing.
    is_occluded: bool,
}

/// `run`: note the demand that caused a producer wake at `now`, then the
/// wake. An occluded wake clears demand, so the occluded slots are not
/// missed, and clears the consumed input, so input taken just before the
/// window was covered does not ride the un-occlusion frame with the whole
/// occlusion as its latency.
#[cfg(feature = "metrics")]
fn record_producer_wake(
    timings: &crate::metrics::WindowTimings,
    pending_input: &mut crate::metrics::InputSpan,
    now: Instant,
    demand: WakeDemand,
) {
    if demand.is_occluded {
        timings.note_demand(now, false);
        pending_input.clear();
    } else {
        if let Some(due) = demand.became_due_at {
            timings.note_demand(due, true);
        }
        if demand.content_pending {
            timings.note_demand(now, true);
        }
    }
    timings.note_wake(now);
}

// Devtools request/receiver aliases used by the `select!` arm. Defined in both
// feature states so the arm and its helpers parse identically (this tokio
// version rejects `#[cfg]` on a `select!` arm). With `devtools` off the request
// type is uninhabited and the receiver is `()`, so the arm can never fire.
#[cfg(feature = "devtools")]
type DevtoolsRequest = crate::devtools::DevtoolsRequest;
#[cfg(feature = "devtools")]
type DevtoolsRequestRx = crate::devtools::DevtoolsRequestRx;

/// Uninhabited stand-in for a devtools request when the feature is off. No
/// value of this type can be constructed, so the `select!` arm's body is
/// statically unreachable.
#[cfg(not(feature = "devtools"))]
enum DevtoolsRequest {}
#[cfg(not(feature = "devtools"))]
type DevtoolsRequestRx = std::convert::Infallible;

/// Await the next devtools request, parking forever when no receiver is
/// attached. The select-loop arm uses this so the branch is inert until the
/// debug socket server wires a receiver in via [`WindowTask::attach_devtools`].
///
/// Once the channel closes (`recv()` returns `None`), the receiver is dropped
/// to `None` so subsequent polls park on `pending()` instead of immediately
/// resolving — otherwise the select loop would busy-spin on a dead channel.
#[cfg(feature = "devtools")]
async fn recv_devtools(rx: &mut Option<DevtoolsRequestRx>) -> Option<DevtoolsRequest> {
    let got = match rx {
        Some(r) => r.recv().await,
        None => return std::future::pending().await,
    };
    if got.is_none() {
        *rx = None; // channel closed — stop polling it
    }
    got
}

/// Feature-off variant: there is no receiver, so always park. The signature
/// matches the enabled variant so the `select!` arm compiles unchanged.
#[cfg(not(feature = "devtools"))]
async fn recv_devtools(_rx: &mut Option<DevtoolsRequestRx>) -> Option<DevtoolsRequest> {
    std::future::pending().await
}

/// The V0 loop's stand-in for a scheduler decision (Task 10 only): slot k of
/// a `frame_interval` grid anchored at the task's creation, like V0's grid.
fn synthesized_produce(now: Instant, interval: Duration, epoch: Instant) -> kui_frame::Produce {
    let k = u64::try_from(now.saturating_duration_since(epoch).as_nanos() / interval.as_nanos())
        .unwrap_or(u64::MAX);
    let begin = epoch + interval * u32::try_from(k).unwrap_or(u32::MAX);
    kui_frame::Produce {
        info: frame_info_at(k, begin, interval, kui_frame::FrameKind::Content),
        budget: interval,
    }
}

/// Resolve the produce-loop rate cap's starting value (audit C3).
///
/// `monitor_interval` is the creation monitor's refresh interval as
/// derived by `animation_frame_interval_for_window`; windows created
/// off-screen (no current monitor / no reported rate) fall back to the
/// optimistic 120 Hz default until `FrameIntervalChanged` reports the
/// real refresh. Mirrors the container's animation-hint seeding, which
/// was already done at creation — the task-side seed was the omission.
#[inline]
fn initial_frame_interval(monitor_interval: Option<Duration>) -> Duration {
    monitor_interval.unwrap_or(Duration::from_micros(8_333))
}

/// Whether `run_step` may run this loop iteration under the produce-loop
/// rate cap (see [`WindowTask::frame_interval`]).
///
/// Fresh pointer input (`fresh_input`) bypasses the cap so crosshair / drag
/// latency stays on-demand; otherwise a frame is produced at most once per
/// `frame_interval` since `last_frame_at`. `frame_interval` is the monitor's
/// nominal refresh — a fixed constant, never a measured frame duration — so
/// this cap cannot reintroduce the historical self-reinforcing-`frame_interval`
/// feedback loop.
#[inline]
fn may_render(
    now: Instant,
    last_frame_at: Instant,
    frame_interval: Duration,
    fresh_input: bool,
) -> bool {
    fresh_input || now.saturating_duration_since(last_frame_at) >= frame_interval
}

/// Feed window focus into the activity policy's input (V1-D17): Ambient
/// registrations fire only in the key window. Returns whether the key state
/// changed.
fn note_window_focus(activity: &mut ActivityState, input: &InputEvent) -> bool {
    let key = match input {
        InputEvent::WindowFocusGained { .. } => true,
        InputEvent::WindowFocusLost { .. } => false,
        _ => return false,
    };
    std::mem::replace(&mut activity.key, key) != key
}

/// How long the produce loop should sleep before its next iteration, or `None`
/// to fall through and render immediately.
///
/// - Render pending and (fresh input OR the cap has elapsed) → `None` (render
///   now).
/// - Render pending but rate-capped → sleep out the remainder of
///   `frame_interval` rather than spinning.
/// - Idle → sleep until the next scheduler deadline (`next_due_at`) but never
///   sooner than the cap; `None` when nothing is scheduled (the loop then
///   blocks on its event channel and wake slot — zero CPU when idle).
#[inline]
fn produce_wake(
    now: Instant,
    needs_render: bool,
    fresh_input: bool,
    last_frame_at: Instant,
    frame_interval: Duration,
    next_due_at: Option<Instant>,
) -> Option<Duration> {
    let next_allowed = last_frame_at + frame_interval;
    if needs_render {
        if fresh_input || now >= next_allowed {
            None
        } else {
            Some(next_allowed.saturating_duration_since(now))
        }
    } else {
        next_due_at.map(|due| due.max(next_allowed).saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::WindowGeometry;
    use wgpu::PresentMode;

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

    /// V1-D17: Ambient registrations fire only in the key window, and window
    /// focus is the key signal.
    #[test]
    fn window_focus_events_drive_the_activity_key() {
        use crate::component::EventTimestamp;
        use crate::frame::FOREGROUND;
        let mut activity = FOREGROUND;
        assert!(
            note_window_focus(
                &mut activity,
                &InputEvent::WindowFocusLost {
                    timestamp: EventTimestamp::now(),
                },
            ),
            "losing focus changes the activity"
        );
        assert!(!activity.key);
        assert!(!note_window_focus(
            &mut activity,
            &InputEvent::MouseMoved {
                x: 0.0,
                y: 0.0,
                timestamp: EventTimestamp::now(),
            },
        ));
        assert!(!activity.key, "other input leaves the key state alone");
        assert!(note_window_focus(
            &mut activity,
            &InputEvent::WindowFocusGained {
                timestamp: EventTimestamp::now(),
            },
        ));
        assert!(activity.key);
        assert!(
            !note_window_focus(
                &mut activity,
                &InputEvent::WindowFocusGained {
                    timestamp: EventTimestamp::now(),
                },
            ),
            "a repeated focus event is no change"
        );
    }

    // -----------------------------------------------------------------------
    // select_present_mode (wiring — verifies DisplayCapsChanged calls through)
    // -----------------------------------------------------------------------

    #[test]
    fn select_present_mode_for_immediate_when_safe_and_supported() {
        let modes = [PresentMode::Fifo, PresentMode::Immediate];
        assert_eq!(
            select_present_mode(&modes, true, true),
            PresentMode::Immediate
        );
    }

    #[test]
    fn select_present_mode_falls_back_to_vsync_when_unsafe() {
        let modes = [PresentMode::Fifo, PresentMode::Immediate];
        // safe_for_immediate = false → must not pick Immediate.
        let mode = select_present_mode(&modes, true, false);
        assert_ne!(mode, PresentMode::Immediate);
    }

    #[test]
    fn select_present_mode_picks_vsync_when_balanced() {
        let modes = [PresentMode::AutoVsync, PresentMode::Immediate];
        // low_latency = false → always vsync.
        let mode = select_present_mode(&modes, false, true);
        assert_ne!(mode, PresentMode::Immediate);
    }

    #[test]
    fn select_present_mode_falls_back_when_immediate_unavailable() {
        // Immediate not in the list → must fall through to vsync.
        let modes = [PresentMode::AutoVsync, PresentMode::Fifo];
        let mode = select_present_mode(&modes, true, true);
        assert_ne!(mode, PresentMode::Immediate);
    }

    // -----------------------------------------------------------------------
    // initial_frame_interval (produce-loop rate-cap seeding, audit C3)
    // -----------------------------------------------------------------------

    #[test]
    fn adopts_the_monitor_interval_when_creation_provides_one() {
        // A 60 Hz monitor's interval must seed the cap at creation —
        // previously the cap stayed at the 120 Hz default until the
        // window MOVED (FrameIntervalChanged fires only from
        // handle_moved / handle_scale_factor_changed), so a never-moved
        // window on 60 Hz built ~2x frames, half dropped at the mailbox.
        assert_eq!(
            initial_frame_interval(Some(Duration::from_micros(16_667))),
            Duration::from_micros(16_667)
        );
    }

    #[test]
    fn falls_back_to_the_120hz_default_without_monitor_info() {
        // Off-screen creation (no current monitor / no reported rate):
        // keep the optimistic 120 Hz default until FrameIntervalChanged
        // reports the real refresh.
        assert_eq!(initial_frame_interval(None), Duration::from_micros(8_333));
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

    // ── produce-loop rate cap (#4.2) ────────────────────────────────────────
    // All offsets are fixed arithmetic on a single base instant, so these are
    // deterministic (no wall-clock flakiness).
    const HZ120: Duration = Duration::from_micros(8_333);

    #[test]
    fn may_render_lets_fresh_input_bypass_the_rate_cap() {
        let last = Instant::now();
        // Zero elapsed, but fresh pointer input → render immediately.
        assert!(may_render(last, last, HZ120, true));
    }

    #[test]
    fn may_render_caps_passive_frames_to_the_interval() {
        let last = Instant::now();
        // Half an interval in, no input → capped (don't render yet).
        assert!(!may_render(last + HZ120 / 2, last, HZ120, false));
        // A full interval in → allowed.
        assert!(may_render(last + HZ120, last, HZ120, false));
    }

    #[test]
    fn produce_wake_falls_through_for_input_or_elapsed_cap() {
        let last = Instant::now();
        // Render pending + fresh input → render now (None).
        assert_eq!(produce_wake(last, true, true, last, HZ120, None), None);
        // Render pending + cap elapsed → render now (None).
        assert_eq!(
            produce_wake(last + HZ120, true, false, last, HZ120, None),
            None
        );
    }

    #[test]
    fn produce_wake_sleeps_out_the_cap_instead_of_spinning() {
        let last = Instant::now();
        // Render pending, no input, a quarter-interval in → must sleep, not spin.
        let wake = produce_wake(last + HZ120 / 4, true, false, last, HZ120, None)
            .expect("a rate-capped pending frame must sleep");
        assert!(wake > Duration::ZERO && wake <= HZ120);
    }

    #[test]
    fn produce_wake_idle_never_wakes_before_the_cap() {
        let last = Instant::now();
        let now = last + HZ120 / 4; // just rendered
        // A ticker due before the cap elapses must still wait for the cap.
        let due_soon = now + Duration::from_micros(500);
        let wake = produce_wake(now, false, false, last, HZ120, Some(due_soon))
            .expect("idle with a pending ticker yields a wake target");
        let cap_remaining = (last + HZ120).saturating_duration_since(now);
        assert!(wake >= cap_remaining, "must not wake before the rate cap");
    }

    #[test]
    fn produce_wake_idle_honors_a_distant_ticker_after_the_cap() {
        let last = Instant::now();
        let now = last + HZ120; // cap already elapsed
        let due_far = now + Duration::from_millis(50);
        let wake = produce_wake(now, false, false, last, HZ120, Some(due_far))
            .expect("a distant ticker yields a wake target");
        assert!(wake >= Duration::from_millis(49) && wake <= Duration::from_millis(51));
    }

    #[test]
    fn produce_wake_idle_with_no_deadline_blocks() {
        let last = Instant::now();
        // Idle, nothing scheduled → None: block on event/redraw, zero CPU.
        assert_eq!(
            produce_wake(last + HZ120, false, false, last, HZ120, None),
            None
        );
    }
}
