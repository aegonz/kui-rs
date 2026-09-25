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
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use winit::window::Window;

use wgpu::PresentMode;

use crate::component::InputEvent;
use crate::damage::FullDamageReason;
use crate::event::{
    AppCommand, AppCommandTx, CoalescedWindowEventDrain, WindowEvent, WindowEventRx, WindowGeometry,
};
use crate::frame::{ActivityState, FOREGROUND, FrameDemand, FrameKind, Lane};
use crate::graphics::{Compositor, WindowSurface, select_present_mode};
use crate::layout::Size;
use crate::metrics::metrics;
use crate::render::PendingWindowGeometry;
use crate::scene::SceneId;
use crate::scheduler::frame_info_at;
use crate::text::DefaultFontFamily;
use crate::view_host::ViewContainer;
use crate::window::{LatencyProfile, WindowId, WindowSessionId, set_focused_element};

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
    /// Receiver for redraw requests from async tasks.
    pub redraw_rx: mpsc::Receiver<()>,
    /// Sender side of the redraw channel, cloned for the render thread so
    /// it can request a re-produce after a transiently skipped present.
    pub redraw_tx: mpsc::Sender<()>,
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
/// The task owns:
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
    /// The window's unique identifier.
    id: WindowId,
    /// The app-facing session id.
    session_id: WindowSessionId,

    /// Window handle for cursor updates.
    ///
    /// winit's `set_cursor()` is thread-safe (uses internal queueing),
    /// so we can call it from the async task without issues.
    window: Arc<Window>,

    /// Handle to this window's render thread, which owns the
    /// [`Compositor`] (GPU surface + damage state) and presents each
    /// [`FrameSnapshot`][crate::render::FrameSnapshot] published to it. The
    /// UI thread holds only this handle — it never touches the surface.
    render_thread: RenderThread,

    /// Present modes the surface advertised at creation (captured before the
    /// compositor moved to the render thread). The UI thread reads these to
    /// re-derive the present mode on `DisplayCapsChanged`; the change then
    /// rides the next snapshot to the render thread.
    available_present_modes: Vec<PresentMode>,

    /// View container managing the component tree.
    container: ViewContainer,

    /// Receiver for events from the main thread.
    event_rx: WindowEventRx,

    /// Receiver for redraw requests from async tasks.
    redraw_rx: mpsc::Receiver<()>,

    /// Sender for main-thread commands.
    command_tx: AppCommandTx,

    /// Current window size (logical pixels).
    size: Size,

    /// Current window scale factor (HiDPI).
    scale_factor: f64,

    /// Pending surface geometry to apply before next render.
    /// We track this separately so multiple geometry events coalesce into one.
    /// Rides the next [`FrameSnapshot`][crate::render::FrameSnapshot] to the
    /// render thread, which resizes the GPU surface from it.
    pending_geometry: Option<PendingWindowGeometry>,

    /// Forced full-damage cause staged for the next snapshot, for a
    /// full repaint that is *not* a resize (un-occlusion: the stale
    /// swap-chain back buffer must be fully repainted). Resize already
    /// forces full damage via `pending_geometry`, so this stays `None`
    /// for resizes.
    pending_full_damage: Option<FullDamageReason>,

    /// Present-mode change staged for the next snapshot
    /// (`DisplayCapsChanged`). The render thread reconfigures the surface
    /// from it before compositing.
    pending_present_mode: Option<PresentMode>,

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

    /// Last active scene reported to the session store.
    last_reported_active_scene_id: Option<SceneId>,
    /// Last IME-allowed state applied to the winit window, so redundant
    /// `set_ime_allowed` calls are skipped (mirrors the cursor dedup).
    /// `None` until the first poll after startup.
    ime_allowed_applied: Option<bool>,
    /// Monotonic per-window frame counter, stamped onto each
    /// [`FrameSnapshot`][crate::render::FrameSnapshot] built by
    /// `render_frame`.
    frame_id: u64,
    /// Set when a `MouseMoved` arrived since the last `render_frame`. Lets the
    /// produce-loop rate cap (`may_render` / `produce_wake`) treat fresh
    /// pointer input as on-demand — bypassing the cap so crosshair / drag
    /// latency stays minimal. Cleared by `render_frame`.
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
    /// The window's activity for the frame policy (V1-D17). `key` comes from
    /// `WindowFocusGained`/`WindowFocusLost` and `occluded` from
    /// `WindowEvent::Occluded`. `low_power` and `reduce_motion` stay false
    /// until display-link-host's OS producers land.
    activity: ActivityState,
    /// Transitional slot counter for `FrameInfo`, until loop-input's
    /// FrameScheduler assigns link slots.
    frame_slot: u64,
    /// Shared with the render thread (audits C4 + C6): set there — BEFORE
    /// the redraw ping — when a transiently skipped present needs a
    /// re-produce, consumed here once per produce attempt as the
    /// `present_retry` frame rider. The retry frame is clean by
    /// construction (the produced snapshot was lost at present; the tree
    /// didn't change), so without this rider the wake would have no demand
    /// and the render thread's retry latch — cleared only by a
    /// returned present submission — would never ping again: permanently stale
    /// content.
    present_retry: Arc<AtomicBool>,
    /// Keeps this window's FrameTimings discoverable through
    /// `kui::metrics::window_timings` for the window's lifetime. Dropping it
    /// unregisters the window. The render thread holds its own `Arc`.
    #[cfg(feature = "metrics")]
    _timings_registration: crate::metrics::WindowTimingsRegistration,
    /// This window's FrameTimings hub (ring, link-slot accountant,
    /// input-latency histograms), shared with the render thread.
    #[cfg(feature = "metrics")]
    timings: Arc<crate::metrics::WindowTimings>,
    /// Redraw-requesting input consumed since the last produced frame.
    #[cfg(feature = "metrics")]
    pending_input: crate::metrics::InputSpan,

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

    /// Visible marker for synthetic devtools pointer input. Positioned when
    /// a pointer command resolves a point, and appended to
    /// the published frame so a human watching the window can see where the
    /// injected pointer is. Inert until the first such command.
    #[cfg(feature = "devtools")]
    devtools_cursor: crate::devtools::DevtoolsCursor,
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
            redraw_rx,
            redraw_tx,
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

        let initial_geometry = WindowGeometry::new(size, 1.0);
        let compositor = Compositor::new(surface, size, text_measurer);
        // Capture the surface's advertised present modes before the
        // compositor moves to the render thread — the UI thread can no
        // longer query the surface once it has crossed the boundary.
        let available_present_modes = compositor.available_present_modes().to_vec();
        // Move the compositor to its dedicated render thread. Surface
        // creation already happened on the main thread; this is the single
        // hand-off across the thread boundary. The redraw sender lets the
        // render thread request a re-produce after a transiently skipped
        // present (the skipped frame's content would otherwise be lost
        // until an unrelated event); the shared flag tags those pings so
        // the retry frame always has demand (audit C4+C6).
        let present_retry = Arc::new(AtomicBool::new(false));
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
        let render_thread = RenderThread::spawn(
            compositor,
            id,
            redraw_tx,
            Arc::clone(&present_retry),
            render_timings,
        );

        Self {
            id,
            session_id,
            window,
            render_thread,
            available_present_modes,
            container,
            event_rx,
            redraw_rx,
            command_tx,
            size,
            scale_factor: 1.0,
            pending_geometry: Some(PendingWindowGeometry::new(
                initial_geometry,
                FullDamageReason::InitialFrame,
            )),
            pending_full_damage: None,
            pending_present_mode: None,
            needs_render: true, // Render initial frame
            is_occluded: false,
            latency_profile,
            low_latency,
            last_reported_active_scene_id: None,
            ime_allowed_applied: None,
            frame_id: 0,
            fresh_pointer_input: false,
            // Produce-loop rate cap, seeded from the creation monitor
            // (audit C3); 120 Hz default only when the monitor is unknown,
            // until `FrameIntervalChanged` reports the real refresh.
            // `last_frame_at` is reset by the initial `render_frame` in
            // `run` before the loop body first consults it.
            frame_interval,
            activity: FOREGROUND,
            frame_slot: 0,
            last_frame_at: Instant::now(),
            present_retry,
            #[cfg(feature = "metrics")]
            _timings_registration: crate::metrics::register_window_timings(&timings),
            #[cfg(feature = "metrics")]
            timings,
            #[cfg(feature = "metrics")]
            pending_input: crate::metrics::InputSpan::default(),
            devtools_rx: None,
            #[cfg(feature = "devtools")]
            screenshot_gpu,
            #[cfg(feature = "devtools")]
            screenshotter: None,
            #[cfg(feature = "devtools")]
            devtools_cursor: crate::devtools::DevtoolsCursor::default(),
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
                    // with a real render_frame.
                    let mut snap = self.container.render_owned_snapshot_reusing(None);
                    // Append the visible devtools cursor marker so a captured
                    // frame shows where the synthetic pointer is, matching the
                    // live window. The screenshot builds its own snapshot off
                    // the present cycle, so the live frame-production overlay
                    // append does not reach it — mirror it here.
                    for (prim, _id) in self.devtools_cursor.primitives(self.frame_id) {
                        snap.primitives.push(prim);
                    }
                    let shooter = self
                        .screenshotter
                        .as_mut()
                        .expect("screenshotter built above");
                    match shooter.capture(
                        &snap.primitives,
                        &snap.boundary_slices,
                        self.size,
                        self.scale_factor as f32,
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
                    crate::devtools::execute(&mut self.container, &command)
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
        let Some((x, y)) = resolve_point(&self.container, target) else {
            return;
        };
        match action {
            DevtoolsCursorAction::Move(_) => self.devtools_cursor.moved_to(x, y),
            DevtoolsCursorAction::Flash(_) => {
                self.devtools_cursor.clicked_at(x, y, self.frame_id);
            }
        }
    }

    /// Update the scale factor for the window.
    pub fn set_scale_factor(&mut self, scale_factor: f64) {
        let geometry = WindowGeometry::new(self.size, scale_factor);
        self.scale_factor = geometry.scale_factor;
        self.container
            .update_viewport_geometry(self.size, self.scale_factor as f32);
        if let Some(pending) = &mut self.pending_geometry {
            pending.geometry = pending.geometry.with_scale_factor(self.scale_factor);
        }
    }

    /// Runs the window task until the channel closes.
    ///
    /// Each iteration:
    /// 1. Block on whichever fires first: shutdown, an input event, a
    ///    `redraw_rx` request, or the next registration deadline.
    /// 2. Apply updates from the woken branch.
    /// 3. If `needs_render` (and not occluded, and not rate-capped), run
    ///    `render_frame()`, which records a
    ///    [`FrameSnapshot`][crate::render::FrameSnapshot] and *publishes* it to
    ///    the render thread, then returns immediately — no GPU work, no vsync
    ///    wait on this thread.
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
        self.render_frame(true);

        loop {
            // Sleep target: the scheduler's next wake. If a frame
            // registration is due at a known future instant, wake then.
            // If `needs_render` is set, fall through immediately (zero
            // sleep) so the loop iterates and renders. If nothing is
            // pending, block on the event/redraw channels indefinitely —
            // zero CPU when idle.
            // Compute the wake target through the produce-loop rate cap.
            // `next_due_at` is queried only when idle (preserving the original
            // fast path). `produce_wake` returns `None` to fall through and
            // render immediately, or a sleep duration that paces the producer
            // to `frame_interval` — fresh pointer input bypasses the cap.
            let now = Instant::now();
            let next_due_at = if self.needs_render {
                None
            } else {
                self.container.scheduler().next_wake()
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
                _ = self.redraw_rx.recv() => {
                    // Redraw requested by async task, scheduler, or the
                    // render thread's present-retry ping.
                    self.needs_render = true;

                    // Drain any additional redraw requests (coalesce).
                    // Coalescing cannot drop render-forcing work: those
                    // sources latch flags on the binding / shared state,
                    // not on the channel payload.
                    let coalesced = drain_pending_redraws(&mut self.redraw_rx);
                    metrics().record_event_drain(1 + coalesced, 1, coalesced);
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
                    self.container.scheduler().request_frame(Lane::Rebuild);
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
                && let Some(due) = self.container.scheduler().next_wake()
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
                record_producer_wake(&self.timings, &mut self.pending_input, now, demand);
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
                self.render_frame(woke_for_input);
            }
        }

        // Window is closing: shut the mailbox so the render thread's
        // `wait_for_snapshot` returns `None`, then join it. A brief blocking
        // join at teardown is acceptable. Idempotent — `RenderThread::drop`
        // is a safety net if we ever exit `run` by some other path.
        self.render_thread.shutdown_and_join();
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

        if drain_pending_redraws(&mut self.redraw_rx) > 0 {
            self.needs_render = true;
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
                self.scale_factor = geometry.scale_factor;
                self.pending_geometry = Some(PendingWindowGeometry::new(
                    geometry,
                    FullDamageReason::Resize,
                ));
                self.needs_render = true;
            }

            WindowEvent::ScaleFactorChanged { geometry } => {
                self.scale_factor = geometry.scale_factor;
                self.pending_geometry = Some(PendingWindowGeometry::new(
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
                self.activity.occluded = occluded;
                if occluded {
                } else {
                    // Force a render on the next loop iteration: the
                    // tree may have changed while we were suspended, and
                    // even if it didn't, the swap chain back buffer is
                    // stale and the OS expects fresh content. Stage full
                    // damage to ride the next snapshot — the render thread
                    // marks the whole viewport before compositing.
                    self.pending_full_damage = Some(FullDamageReason::InitialFrame);
                    self.needs_render = true;
                    self.window.request_redraw();
                }
            }

            WindowEvent::ThemeChanged { scheme } => {
                if self.container.set_system_color_scheme(scheme) {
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
                self.container.set_animation_frame_interval(interval);
                // Also drive the produce-loop rate cap from the monitor's
                // nominal refresh (see `frame_interval` field / `run` doc).
                self.frame_interval = interval;
                #[cfg(feature = "metrics")]
                self.timings.set_frame_interval(Instant::now(), interval);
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
                self.pending_present_mode = Some(new_mode);
                // No needs_render, deliberately (audit J11c — verified
                // benign): present mode only affects how a frame is
                // PRESENTED, so this event schedules no wake of its own.
                // The staged mode waits in `pending_present_mode` until
                // the next frame is produced for any other reason and is
                // consumed by that frame (`render_frame` moves it onto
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
                // crosshair / drag latency). Cleared by `render_frame`.
                if matches!(input, InputEvent::MouseMoved { .. }) {
                    self.fresh_pointer_input = true;
                }
                // A policy-held registration reports no wake (`next_wake`
                // skips it), so a focus change produces one attempt: Ambient
                // registrations resume, or repaint their rest state
                // (demand-api decision 10).
                if note_window_focus(&mut self.activity, input) {
                    self.needs_render = true;
                }

                // Process the input event through the container.
                // Redraws are triggered by:
                // 1. DirtyRegistry when reactive state changes (push-based)
                // 2. ViewContainer's request_redraw() when visual state changes (hover, focus)
                let outcome = self.container.handle_input_outcome(input.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    #[cfg(feature = "metrics")]
                    self.note_consumed_input(input.timestamp().instant);
                }
                self.update_global_focus_snapshot();
                self.sync_active_scene_state();

                // Apply cursor changes if needed
                self.apply_cursor_if_changed();
            }

            WindowEvent::PointerSignal(ref signal) => {
                let outcome = self.container.handle_pointer_signal_input(signal.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    #[cfg(feature = "metrics")]
                    self.note_consumed_input(signal.timestamp().instant);
                }
                self.update_global_focus_snapshot();
                self.sync_active_scene_state();
                self.apply_cursor_if_changed();
            }

            WindowEvent::PointerGesture(ref gesture) => {
                let outcome = self.container.handle_pointer_gesture_input(gesture.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    #[cfg(feature = "metrics")]
                    self.note_consumed_input(gesture.timestamp().instant);
                }
                self.update_global_focus_snapshot();
                self.sync_active_scene_state();
                self.apply_cursor_if_changed();
            }

            WindowEvent::WheelSequence(ref sequence) => {
                let outcome = self.container.handle_wheel_sequence_input(sequence.clone());
                if outcome.needs_redraw()
                    || outcome.needs_accessibility()
                    || outcome.is_capture_request()
                    || outcome.is_release_request()
                {
                    self.needs_render = true;
                    #[cfg(feature = "metrics")]
                    self.note_consumed_input(sequence.timestamp().instant);
                }
                self.update_global_focus_snapshot();
                self.sync_active_scene_state();
                self.apply_cursor_if_changed();
            }

            // Accessibility requests remain a dedicated data-plane event so
            // they do not masquerade as device input.
            WindowEvent::AccessibilityAction(request) => {
                let result = self.container.handle_accessibility_action(&request);
                if result.is_handled() {
                    self.needs_render = true;
                }
                self.update_global_focus_snapshot();
                self.sync_active_scene_state();
            }
        }
    }

    fn update_global_focus_snapshot(&self) {
        set_focused_element(self.session_id, self.container.focused_element());
    }

    fn sync_active_scene_state(&mut self) {
        let active_scene_id = self.container.active_scene_id().cloned();
        if active_scene_id == self.last_reported_active_scene_id {
            return;
        }

        self.last_reported_active_scene_id = active_scene_id.clone();
        let _ = self.command_tx.send(AppCommand::UpdateSessionState {
            session_id: self.session_id,
            active_scene_id,
        });
    }

    /// Apply cursor style if it changed.
    ///
    /// Checks if the cursor style changed during event processing and
    /// updates the OS cursor if needed. This avoids redundant `set_cursor`
    /// calls when the cursor hasn't changed.
    fn apply_cursor_if_changed(&mut self) {
        let interaction_state = self.container.interaction_state_mut();

        if interaction_state.cursor_changed() {
            let cursor_style = interaction_state.current_cursor();
            self.window.set_cursor(cursor_style.to_winit());
            interaction_state.acknowledge_cursor_change();
        }

        if interaction_state.cursor_visibility_changed() {
            let visible = interaction_state.is_cursor_visible();
            self.window.set_cursor_visible(visible);
            interaction_state.acknowledge_cursor_visibility_change();
        }

        self.apply_pointer_grab_if_changed();
        self.apply_ime_if_changed();
    }

    /// Mirror the focused element's text-input interest into the OS IME
    /// state (audit C-004).
    ///
    /// Without `set_ime_allowed(true)` the platform never delivers
    /// `Ime::*` events, so composition (CJK input, dead keys) cannot
    /// reach the focused text field. Enabled exactly while a text input
    /// is focused — leaving IME on globally would swallow plain
    /// keystrokes into composition on some layouts. Like `set_cursor`,
    /// winit queues the call internally, so it is safe from the window
    /// task thread.
    fn apply_ime_if_changed(&mut self) {
        let desired = self.container.focused_element_accepts_text_input();
        if self.ime_allowed_applied != Some(desired) {
            self.window.set_ime_allowed(desired);
            self.ime_allowed_applied = Some(desired);
        }
    }

    /// Apply the OS-level pointer grab state if it changed.
    ///
    /// While a [`crate::interaction::PointerSession`] is active some
    /// platforms benefit from confining the OS cursor to the window so
    /// winit keeps delivering `CursorMoved` past the window edge.
    ///
    /// **macOS**: skipped. AppKit delivers `mouseDragged:` past the
    /// window edge for the duration of a held mouse button without any
    /// extra opt-in. Calling `set_cursor_grab` here would route to
    /// `CursorGrabMode::Locked` (the only mode winit supports on macOS),
    /// which pins the cursor to a fixed position — visually the cursor
    /// freezes mid-drag.
    ///
    /// **Windows / X11**: uses [`winit::window::CursorGrabMode::Confined`].
    /// The cursor stays free inside the window but cannot exit, so winit
    /// keeps streaming motion past the would-be window edge.
    ///
    /// **Wayland**: `Confined` is not supported; winit returns `Err`.
    /// We deliberately do *not* fall back to
    /// [`winit::window::CursorGrabMode::Locked`] because Locked has
    /// pointer-lock semantics (fixed-position cursor for FPS-style
    /// input) and would freeze the cursor mid-drag. Past-edge tracking
    /// is lost on Wayland; the gesture still operates correctly inside
    /// the window.
    ///
    /// Failures are logged but do not block dispatch.
    fn apply_pointer_grab_if_changed(&mut self) {
        let interaction_state = self.container.interaction_state_mut();
        if !interaction_state.pointer_grab_changed() {
            return;
        }
        let grab = interaction_state.is_pointer_grab_active();
        interaction_state.acknowledge_pointer_grab_change();

        if !Self::platform_supports_confined_grab() {
            return;
        }

        let mode = if grab {
            winit::window::CursorGrabMode::Confined
        } else {
            winit::window::CursorGrabMode::None
        };
        if let Err(err) = self.window.set_cursor_grab(mode) {
            tracing::warn!(
                ?err,
                grab,
                window_id = ?self.id,
                "set_cursor_grab failed; drag continues inside window only"
            );
        }
    }

    /// Whether the current platform supports
    /// [`winit::window::CursorGrabMode::Confined`] — the only grab mode
    /// whose semantics match drag continuation past the window edge.
    ///
    /// macOS and Wayland are excluded. macOS doesn't need a grab; Wayland
    /// only supports the wrong-semantics `Locked` mode.
    #[inline]
    const fn platform_supports_confined_grab() -> bool {
        !cfg!(target_os = "macos")
    }

    /// Produce one frame, or clean-skip the wake.
    ///
    /// 1. Fire this slot's registrations with `SchedulerBinding::fire`. What
    ///    fired, plus the riders, is the frame's demand (ADR-047 rule 2).
    /// 2. With empty demand the wake is clean: nothing is recorded or
    ///    published. Otherwise rebuild → layout → a11y → record → publish.
    /// 3. `end_frame`: the transitional re-arm, deleted by loop-input.
    ///
    /// Deadline work (tooltip hover dwell, scrollbar idle fade, caret
    /// blink, long-press) is parked frame registrations (`resume_at` or
    /// `ControlFlow::WaitUntil`). `next_wake` folds in their deadlines,
    /// and step 1 of the slot at a deadline fires them as demand.
    #[allow(clippy::too_many_lines)]
    fn render_frame(&mut self, woke_for_input: bool) {
        profiling::scope!("kui::render_frame");
        let start = Instant::now();
        // Allocation accounting baseline. Compiles out without the
        // `metrics` feature: the snapshot read is two `Relaxed` loads of
        // process-static atomics regardless, but the value is dropped on
        // the floor when there is no consumer.
        #[cfg(feature = "metrics")]
        let alloc_snapshot_start = crate::alloc_counter::snapshot();
        self.container.set_animation_time(start);

        let scheduler = self.container.scheduler().clone();
        // ADR-047 rule 2: fire this slot's registrations. What fired is
        // demand, and the binding has already marked every fired target;
        // what is merely registered is not demand.
        let info = frame_info_at(
            self.frame_slot,
            start,
            self.frame_interval,
            produce_frame_kind(
                self.frame_id == 0,
                woke_for_input,
                self.pending_geometry.is_some(),
            ),
        );
        self.frame_slot = self.frame_slot.wrapping_add(1);
        let fired = scheduler.fire(&info, &self.activity);
        #[cfg(feature = "metrics")]
        let tick_fired = !fired.is_empty();

        // The frame's demand is the fired lanes plus the riders that
        // loop-input re-homes onto the FrameScheduler. Empty demand is a
        // clean wake: nothing is recorded or published, and the render thread
        // keeps the last frame on screen. The retry flag is consumed before
        // the decision, so a raised flag always renders (audit C4).
        let riders = FrameRiders {
            input: woke_for_input,
            present_retry: self.present_retry.swap(false, Ordering::AcqRel),
            pending_marks: self.container.has_pending_dirty()
                || self.container.dirty_registry().has_layout_changed(),
            geometry: self.pending_geometry.is_some(),
            full_damage: self.pending_full_damage.is_some(),
            present_mode: self.pending_present_mode.is_some(),
        };
        let demand = frame_demand(fired.lanes, riders);
        scheduler.recycle(fired);
        if demand.is_empty() {
            scheduler.end_frame();
            self.needs_render = false;
            self.last_frame_at = Instant::now();
            #[cfg(feature = "metrics")]
            record_clean_skip(&self.timings, &mut self.pending_input, start);
            return;
        }

        // Stage geometry for the snapshot. The container resizes here (UI
        // concern, must precede recording); the GPU-surface resize rides the
        // snapshot and happens on the render thread.
        let pending_geometry = self.apply_pending_geometry();
        // Timestamps are only consumed by the metrics recorder below.
        #[cfg_attr(not(feature = "metrics"), allow(unused_variables))]
        let (after_rebuild, after_layout) = self.rebuild_layout_and_accessibility();
        #[cfg(feature = "metrics")]
        let after_a11y = Instant::now();

        // Collect primitives from the component tree into an owned, `Send`
        // snapshot and publish it to the render thread, which owns the GPU
        // surface + damage state and presents asynchronously. The UI thread
        // never blocks on GPU/vsync — it hands the frame off and loops.
        let mut snapshot = {
            profiling::scope!("kui::collect_primitives");
            // Recycle a spent snapshot shell when one is pooled (audit
            // C7): the recorded stream moves into the shell whole and
            // the shell's spent buffers go back to the recording
            // context (audit C-017) — no full-stream allocation OR
            // copy per frame.
            let shell = self.render_thread.take_shell();
            self.container.render_owned_snapshot_reusing(shell)
        };
        #[cfg_attr(not(feature = "metrics"), allow(unused_variables))]
        let after_render = Instant::now();
        self.frame_id = self.frame_id.wrapping_add(1);
        snapshot.frame_id = self.frame_id;
        snapshot.viewport = self.size;
        snapshot.scale_factor = self.scale_factor;
        // Render-thread surface/damage mutations ride the frame they apply
        // to (so they are ordered against it with no separate channel).
        snapshot.pending_geometry = pending_geometry;
        snapshot.present_mode = self.pending_present_mode.take();
        snapshot.force_full_damage =
            full_damage_to_ride(pending_geometry.is_some(), self.pending_full_damage.take());
        // This frame consumed any fresh pointer input; clear the flag so the
        // produce-loop rate cap re-arms on the next MouseMoved.
        self.fresh_pointer_input = false;
        #[cfg(feature = "metrics")]
        self.stamp_ui_frame(
            &mut snapshot,
            UiStageInstants {
                produce_start: start,
                rebuilt: after_rebuild,
                laid_out: after_layout,
                a11y_done: after_a11y,
                recorded: after_render,
            },
            tick_fired,
        );

        // Append the visible devtools cursor marker over the recorded frame.
        // Kept 1:1 with `primitive_ids`; forces a full redraw this frame so
        // the damage differ does a clean repaint without needing perfectly
        // stable diff ids for the reserved overlay primitives.
        #[cfg(feature = "devtools")]
        {
            let overlay = self.devtools_cursor.primitives(snapshot.frame_id);
            if !overlay.is_empty() {
                for (prim, id) in overlay {
                    snapshot.primitives.push(prim);
                    snapshot.primitive_ids.push(id);
                }
                snapshot.force_full_damage =
                    snapshot.force_full_damage.or(Some(FullDamageReason::Input));
            }
        }

        {
            profiling::scope!("kui::publish_frame");
            // Hand the frame off to the render thread's latest-wins mailbox.
            // Non-blocking: the UI thread never waits on GPU/vsync here;
            // surface-acquire / queue-submit / present happen on the render
            // thread.
            self.render_thread.publish(snapshot);
        }
        let after_publish = Instant::now();
        // The UI is caught up on production: the frame is handed off. Clear
        // `needs_render` here — the same anti-spin contract the old inline
        // `apply_surface_frame_status` enforced, now that present is async
        // on the render thread. The next OS event (input, resize, occlusion
        // change, reactive dirty) re-arms us.
        self.needs_render = false;
        // Stamp the produce time for the rate cap (see `last_frame_at`).
        self.last_frame_at = after_publish;

        #[cfg(feature = "metrics")]
        {
            let stamps = FramePhaseStamps {
                start,
                after_rebuild,
                after_layout,
                after_render,
                after_publish,
            };
            record_frame_phase_metrics(stamps, alloc_snapshot_start);
        }

        // The transitional re-arm (transport until loop-input): wake the host
        // when a registration is due within the next frame interval.
        {
            profiling::scope!("kui::end_frame");
            scheduler.end_frame();
        }
        // KUI v2 V0 link slots (write-only): after the post-frame re-arm,
        // keep demand alive for content already pending, or release a lane
        // that no wake will follow. A continuing lane was noted in
        // `stamp_ui_frame`.
        #[cfg(feature = "metrics")]
        record_post_frame_demand(
            &self.timings,
            after_publish,
            tick_fired,
            self.frame_content_pending_now(),
            scheduler.has_scheduled_frame(),
        );
        // Frame marker used by the optional Puffin CPU profiler.
        // Without a backend feature this macro expands to nothing.
        profiling::finish_frame!();
    }

    /// Take the coalesced pending geometry (if any), apply the UI-side half
    /// (logical size + scale factor via the container's viewport geometry,
    /// which must precede recording), and return the geometry so the caller
    /// can ride it on the snapshot. The GPU-surface resize (+ full-damage
    /// reseed) is the render thread's job, driven by [`Compositor::resize`]
    /// from that snapshot.
    fn apply_pending_geometry(&mut self) -> Option<PendingWindowGeometry> {
        let pending = self.pending_geometry.take()?;
        let geometry = pending.geometry;
        self.size = geometry.logical_size;
        self.scale_factor = geometry.scale_factor;
        self.container
            .update_viewport_geometry(self.size, self.scale_factor as f32);
        Some(pending)
    }

    /// CPU phase: rebuild → layout → cursor / focus / scene sync →
    /// accessibility tree send. Returns `(after_rebuild, after_layout)`
    /// timestamps so the caller can record per-phase frame metrics.
    fn rebuild_layout_and_accessibility(&mut self) -> (Instant, Instant) {
        let tree_or_overlay_changed = {
            profiling::scope!("kui::rebuild");
            // Phase boundary: rebuild (reconcile pass).
            self.container.rebuild()
        };
        let after_rebuild = Instant::now();

        {
            profiling::scope!("kui::layout");
            self.container.layout();
        }
        // `rebuild()` refreshes cursor-only state changes; `layout()`
        // refreshes after path/layout changes. Apply the pending OS
        // update here without resolving the cursor a second time.
        self.apply_cursor_if_changed();
        self.update_global_focus_snapshot();
        self.sync_active_scene_state();
        let after_layout = Instant::now();

        // Accessibility change-gate: rebuild + send the AccessKit tree only when
        // something it depends on changed (tree / overlay / layout / focus, or a
        // pending live-region announcement). A paint-only frame — the mouse-move
        // hot path — skips the full-tree walk and the cross-thread send. See
        // `ViewContainer::accessibility_tree_update_if_changed`.
        if let Some(update) = {
            profiling::scope!("kui::accessibility_update");
            self.container
                .accessibility_tree_update_if_changed(tree_or_overlay_changed)
        } {
            profiling::scope!("kui::accessibility_send");
            let _ = self.command_tx.send(AppCommand::AccessibilityUpdate {
                session_id: self.session_id,
                update,
            });
        }
        (after_rebuild, after_layout)
    }

    /// Stamp the UI stages and consumed input onto the outgoing snapshot,
    /// and account the produced frame to its link slot, keeping its lane
    /// demanded when `tick_fired`. Runs before `RenderThread::publish`
    /// hands the frame over. Write-only: nothing here feeds back into gating
    /// or pacing.
    #[cfg(feature = "metrics")]
    fn stamp_ui_frame(
        &mut self,
        snapshot: &mut crate::render::FrameSnapshot,
        ui: UiStageInstants,
        tick_fired: bool,
    ) {
        snapshot.timings = record_produced_frame(
            &self.timings,
            snapshot.frame_id,
            ui,
            &mut self.pending_input,
            tick_fired,
        );
    }

    /// [`frame_content_pending`] on this window's live state. Read-only.
    #[cfg(feature = "metrics")]
    fn frame_content_pending_now(&self) -> bool {
        frame_content_pending(
            self.container.scheduler(),
            self.container.has_pending_dirty(),
            &self.present_retry,
            self.pending_geometry.is_some() || self.pending_full_damage.is_some(),
        )
    }

    /// `process_event`: a redraw-requesting input received on the main
    /// thread at `received` was dequeued now.
    #[cfg(feature = "metrics")]
    fn note_consumed_input(&mut self, received: Instant) {
        record_input_demand(
            &self.timings,
            &mut self.pending_input,
            received,
            Instant::now(),
            self.is_occluded,
        );
    }
}

/// Per-phase `Instant` stamps captured during `render_frame`. Threaded
/// to the metrics recorder so it doesn't have to take five separate args.
///
/// Phase 2 note: the UI thread can no longer measure present — it is async
/// on the render thread. These stamps therefore cover the UI pipeline only,
/// ending at *publish* (the mailbox hand-off), not at submission. Cross-thread
/// publish-to-present-submission latency is collected by the render thread.
#[cfg(feature = "metrics")]
#[derive(Clone, Copy)]
struct FramePhaseStamps {
    start: Instant,
    after_rebuild: Instant,
    after_layout: Instant,
    after_render: Instant,
    after_publish: Instant,
}

/// Record per-phase frame Durations and the per-frame allocation delta
/// into the global metrics collector. Render phase here = primitive
/// collection + snapshot publish (present is async on the render thread
/// and not counted), surfaced as one bucket so the `metrics` snapshot
/// matches what tracing logs report on slow frames.
#[cfg(feature = "metrics")]
fn record_frame_phase_metrics(
    s: FramePhaseStamps,
    alloc_snapshot_start: crate::alloc_counter::AllocSnapshot,
) {
    let rebuild_dur = s.after_rebuild.duration_since(s.start);
    let layout_dur = s.after_layout.duration_since(s.after_rebuild);
    let render_dur = s.after_render.duration_since(s.after_layout);
    let render_phase_dur = render_dur + s.after_publish.duration_since(s.after_render);
    let total = s.after_publish.duration_since(s.start);
    crate::metrics::metrics().record_frame_phase_times(
        rebuild_dur,
        layout_dur,
        render_phase_dur,
        total,
    );
    let alloc_delta = crate::alloc_counter::snapshot().delta_since(alloc_snapshot_start);
    crate::metrics::metrics().record_frame_allocs(alloc_delta);
}

/// Instants `render_frame` captures for the UI stages of one produced frame
/// (KUI v2 V0 FrameTimings).
#[cfg(feature = "metrics")]
#[derive(Clone, Copy)]
struct UiStageInstants {
    produce_start: Instant,
    rebuilt: Instant,
    laid_out: Instant,
    a11y_done: Instant,
    recorded: Instant,
}

/// Build the UI half of a frame's FrameTimings record. `RenderThread::publish`
/// stamps `Published`, and the render thread stamps the render stages.
#[cfg(feature = "metrics")]
fn ui_frame_timings(
    frame_id: u64,
    slot_index: u64,
    ui: UiStageInstants,
    input: crate::metrics::InputSpan,
) -> kui_frame::timings::FrameTimings {
    use kui_frame::timings::{FrameStage, FrameTimings};

    let mut record = FrameTimings::new(frame_id);
    record.slot_index = slot_index;
    record.set_stamp(FrameStage::ProduceStart, ui.produce_start);
    record.set_stamp(FrameStage::Rebuilt, ui.rebuilt);
    record.set_stamp(FrameStage::LaidOut, ui.laid_out);
    record.set_stamp(FrameStage::A11yDone, ui.a11y_done);
    record.set_stamp(FrameStage::Recorded, ui.recorded);
    input.apply_to(&mut record);
    record
}

// ---------------------------------------------------------------------------
// KUI v2 V0 link-slot demand (`metrics`). Write-only: these helpers only
// record. They never feed `frame_demand`, `needs_render`, `last_frame_at`,
// `may_render` or `produce_wake`. The free `record_*` helpers read no clock.
// The `metrics` path reads it elsewhere (`after_a11y` in `render_frame`, the
// dequeue instant in `note_consumed_input`, and the `set_frame_interval`
// instant in `process_event`), and none of those instants feeds pacing.
//
// Demand is ADR-047's "pending content or unprocessed input". It is noted
// where it arises, before the wake it causes:
// - redraw-requesting input, at its dequeue instant (`record_input_demand`);
// - a registration that became due while the loop slept, at its due
//   instant, and the frame riders, at the wake (`record_producer_wake`);
// - after a produced frame: from the frame's start when its tick produced
//   content, so the lane continues (`record_produced_frame`), and from its
//   publish when content for the next frame is already pending
//   (`record_post_frame_demand`), which also releases a lane that no wake
//   will follow.
// An occluded window presents nothing, so its wakes clear demand and the
// input it consumed.
//
// `needs_render` is not demand. The produce loop wakes twice per frame: the
// scheduler's post-frame re-arm (`end_frame`) pings the window's redraw
// channel right after every produced or clean-skipped frame, the redraw arm
// sets `needs_render` whether or not anything will fire, and the rate-cap
// sleep wake then renders. Counting that `needs_render` as demand read the
// STATE-13 frozen spinner as about 25% missed slots.
//
// Demand comes only from lanes that fired: ADR-047 rule 2. `render_frame`
// reads it from `SchedulerBinding::fire`'s `FiredDemand` (`tick_fired`). A
// lane that fired this frame stays demanded from the frame's start, because
// a lane that produced content this frame is expected to produce the next.
// The lane ends when a later wake produces or clean-skips, or at the publish
// when no wake will follow. A registration that fires is demand whether or
// not it marks anything (the Spinner; STATE-13). A registration that is
// merely registered is not: paused, parked on a deadline, or held by the
// activity policy. KUI v2 V1 replaced V0's mark-generation approximation
// ("C-prime") with this rule.
//
// Known errors. The figures were measured on 2026-09-23, during review, with
// a production-loop model that is not committed: it drives these helpers
// through `run`'s produce loop (tokio's whole-millisecond timer, 150 µs wake
// latency, 0.7 ms of UI work and 0.7 ms to present) against a ground truth of
// demand-active slots with no frame started in them. Committed tests
// reproduce the lane-end and throttled-ticker figures in their own harness.
// The ProduceLoop test
// `link_slots_bound_a_throttled_marking_ticker_under_a_feed` reads 31 missed
// over 10 s, alone and under a 20/s feed (51 under the feed before the lane
// release), and `link_slots_release_a_lane_that_ends_without_a_re_arm` reads
// a released lane as 0 missed over a 1 s park (118 held). Every other figure
// (the feed-only 8 against 2 and 33 against 1, the 1.2/1.1/0.9 split, the 20
// over 102 animation ends, the 597 over a 5 s tail) comes from the model
// alone.
// - Onsets count at any point in a slot (`LinkSlotAccountant`). An onset late
//   in a slot whose frame starts just after the boundary counts one miss, and
//   so does an idle publish that the rate cap defers across a boundary. On a
//   window driven only by a data feed this error dominates `slots_missed`: a
//   20/s feed reads 8 missed against a truth of 2 (0.6 a second spurious),
//   and a 54/s feed 33 against 1 (2.75% of slots against 0.08%). V0 gates
//   must read `slots_missed` on feed-driven scenes with that in mind.
// - A throttled paint-marking ticker (10 Hz, a blink shape) reads about 3.2
//   spurious misses a second: 1.2 from its became-due onsets (the wake
//   latency past the due instant crosses a boundary), 1.1 from its lane ends
//   (a firing on a clean registry wakes the host, so its lane holds until
//   the follow-up rate-cap wake clean-skips), and 0.9 from firings whose UI
//   work crosses a boundary (the any-point rule above). With 1 ms of wake latency
//   it is 4.5 a second, the lane-end term 2.4. A feed that dirties the
//   registry before a firing releases that lane at the publish: 2.6 a second
//   under a 20/s feed and 5.0 under 54/s, feed onsets included.
// - A present that lands after its produce slot closed leaves that slot
//   missed although the frame reached the screen (`late_presents` counts
//   it), one extra miss per late present. A hitch therefore reads one more
//   than ADR-047's present-interval count: 13 for a 100 ms frame whose
//   present interval repeats 12 refreshes. V0 gates on missed refreshes per
//   ADR-047 should read hitches from the present-interval distribution in
//   the FrameTimings ring, and use `slots_missed` for demand-miss rates.
// - A lane that stops producing content (an animation that ends, a ticker
//   that stops marking) after a tick that woke the host stays demanded until
//   the next wake clean-skips: at most one spurious miss per end (20 over 102
//   animation ends). `has_scheduled_frame()` cannot end such a lane, because
//   the last tick's own mark sets it through the registry's wake, so the lane
//   check leaves it out; dropping it changed nothing here. When it is false
//   after the post-frame re-arm, no wake follows, and
//   `record_post_frame_demand` releases the lane at the publish. Held
//   instead, a lane whose last tick ran on an already-dirty registry read
//   every parked slot as missed (597 over a 5 s idle tail).
// - Cross-thread order. A continuing lane is noted with the produce under one
//   lock of the hub, before `RenderThread::publish` hands the frame over, so
//   nothing interleaves the two and this frame's own present cannot precede
//   them. They are noted from `start` but taken mid-frame, so the previous
//   frame's present can commit first and open slots after `start`'s slot
//   with the demand active before the frame. That is harmless in practice:
//   only a constructed onset undercounts, by one. Pending content is noted
//   after the publish, from `after_publish`: a present that commits before
//   that note opens the slots up to its commit without the content's
//   demand, at most one when the UI thread is not preempted between
//   `after_publish` and the note, and up to present latency / T slots when
//   it is (T the refresh interval). The lane release in
//   `record_post_frame_demand`, `note_demand(after_publish, false)`, runs at
//   the same late point with the opposite sign: a present that commits
//   before it opens the slots up to its commit with the ending lane still
//   demanded, and overcounts them. That is bounded by
//   ceil(present latency / T) per release, and never worse than the hold it
//   replaced. With the render thread winning the race at all 120 lane ends
//   of a model run, it added 10 misses at 0.7 ms of present latency, 43 at
//   3 ms and 84 at 6 ms, at most one per end.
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
    present_retry: &AtomicBool,
    has_staged_surface_work: bool,
) -> bool {
    has_pending_dirty
        || has_staged_surface_work
        || scheduler.has_pending_requests()
        || present_retry.load(Ordering::Acquire)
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

/// `process_event`: a redraw-requesting input received on the main thread at
/// `received` was dequeued at `dequeued`. It rides the next produced frame,
/// and it is demand from its dequeue. Input consumed while the window is
/// occluded is dropped: nothing presents it until the window is uncovered.
#[cfg(feature = "metrics")]
fn record_input_demand(
    timings: &crate::metrics::WindowTimings,
    pending_input: &mut crate::metrics::InputSpan,
    received: Instant,
    dequeued: Instant,
    is_occluded: bool,
) {
    if is_occluded {
        return;
    }
    pending_input.note(received, dequeued);
    timings.note_demand(dequeued, true);
}

/// `render_frame`: the wake that started at `start` had empty demand and was
/// clean-skipped. Its input never reaches a frame.
#[cfg(feature = "metrics")]
fn record_clean_skip(
    timings: &crate::metrics::WindowTimings,
    pending_input: &mut crate::metrics::InputSpan,
    start: Instant,
) {
    timings.note_clean_skip(start);
    pending_input.clear();
}

/// `render_frame` (`stamp_ui_frame`): a frame started production at
/// `ui.produce_start`. Accounts it to its link slot and returns its UI
/// record, carrying the input consumed since the previous frame.
///
/// When `tick_fired` (`SchedulerBinding::fire` fired a lane, see
/// `FiredDemand::is_empty`), the lane that produced this frame's content stays
/// demanded from the frame's start, so a slot the producer steps over
/// (PERF-01's T+δ cadence) and every slot a long frame spans count as
/// missed. Noted from the publish instead, a frame longer than about 2T
/// would open the slots it spans without demand, and any hitch would read as
/// at most two misses. The lane is noted with the produce under one lock of
/// the hub, so a present the render thread commits concurrently cannot open
/// a slot between the two.
#[cfg(feature = "metrics")]
fn record_produced_frame(
    timings: &crate::metrics::WindowTimings,
    frame_id: u64,
    ui: UiStageInstants,
    pending_input: &mut crate::metrics::InputSpan,
    tick_fired: bool,
) -> kui_frame::timings::FrameTimings {
    let slot_index = timings.note_produced_keeping_demand(ui.produce_start, tick_fired);
    ui_frame_timings(frame_id, slot_index, ui, std::mem::take(pending_input))
}

/// `render_frame`, after the post-frame re-arm (`SchedulerBinding::end_frame`):
/// settle the demand past the published frame.
///
/// Content already pending for the next frame ([`frame_content_pending`])
/// arrived during this frame, so it keeps demand alive from the publish.
///
/// Otherwise the lane noted with this frame (`tick_fired`, see
/// [`record_produced_frame`]) is released at the publish when
/// `frame_scheduled` (`has_scheduled_frame()`) is false. Read after the
/// re-arm, that flag is false only when no scheduler ping has gone out since
/// `fire` cleared it: the tick's own mark did not wake the host (the registry
/// was already dirty) and the re-arm did not fire (the lane ended, or a
/// throttled registration is not due within a frame). No scheduler wake
/// follows to clean-skip and clear the lane, and a lane held through the park
/// would read every parked slot as missed. Whatever wakes the loop next
/// (input, a publish, a due registration) notes its own demand. When the flag
/// is true, a redraw wake is already queued, and the rate-cap wake after it
/// renders or clean-skips, which bounds the hold. The same flag cannot guard
/// the lane itself: the last tick's own mark sets it through the registry's
/// wake.
#[cfg(feature = "metrics")]
fn record_post_frame_demand(
    timings: &crate::metrics::WindowTimings,
    after_publish: Instant,
    tick_fired: bool,
    content_pending: bool,
    frame_scheduled: bool,
) {
    if content_pending {
        timings.note_demand(after_publish, true);
    } else if tick_fired && !frame_scheduled {
        timings.note_demand(after_publish, false);
    }
}

/// Work that reaches the producer outside the fired lanes. loop-input
/// re-homes these onto the FrameScheduler. Each rider maps to the lane its
/// frame needs.
#[derive(Clone, Copy, Debug, Default)]
struct FrameRiders {
    /// An event-channel wake (ADR-029's input frame, until loop-input's input
    /// rule).
    input: bool,
    /// The render thread's transient-skip retry (audit C4).
    present_retry: bool,
    /// Marks already pending in the dirty registry: an input handler or an
    /// async write marked, and its wake coalesced.
    pending_marks: bool,
    /// A staged resize or scale change.
    geometry: bool,
    /// Staged full damage (un-occlusion).
    full_damage: bool,
    /// A staged present-mode change.
    present_mode: bool,
}

/// A slot's frame demand: the lanes that fired (ADR-047 rule 2) plus the
/// riders. Empty demand means the wake is clean and produces nothing.
fn frame_demand(fired: FrameDemand, riders: FrameRiders) -> FrameDemand {
    let mut demand = fired;
    if riders.input || riders.pending_marks {
        demand.insert(Lane::Rebuild);
    }
    if riders.geometry {
        demand.insert(Lane::Layout);
    }
    if riders.present_retry || riders.full_damage || riders.present_mode {
        demand.insert(Lane::Paint);
    }
    demand
}

fn drain_pending_redraws(redraw_rx: &mut mpsc::Receiver<()>) -> u64 {
    let mut drained = 0;
    while redraw_rx.try_recv().is_ok() {
        drained += 1;
    }
    drained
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

/// Pick the standalone full-damage cause to ride a snapshot.
///
/// A resize already forces full damage on the render thread (via
/// [`Compositor::resize`]), so a standalone `force_full_damage` would be
/// redundant whenever geometry rides the same frame — suppress it. With no
/// resize, carry the staged cause (currently only un-occlusion) through so
/// the stale swap-chain back buffer is fully repainted.
#[inline]
fn full_damage_to_ride(
    has_pending_geometry: bool,
    staged: Option<FullDamageReason>,
) -> Option<FullDamageReason> {
    if has_pending_geometry { None } else { staged }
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

/// Whether `render_frame` may run this loop iteration under the produce-loop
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

/// The kind of frame a produce attempt makes, for its `FrameInfo`. This is
/// transitional until loop-input's FrameScheduler classifies slots.
const fn produce_frame_kind(initial: bool, woke_for_input: bool, resized: bool) -> FrameKind {
    if initial {
        FrameKind::Initial
    } else if resized {
        FrameKind::Resize
    } else if woke_for_input {
        FrameKind::Input
    } else {
        FrameKind::Animation
    }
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
///   blocks on its event/redraw channels — zero CPU when idle).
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

    #[test]
    fn produce_frame_kind_prefers_initial_then_resize_then_input() {
        use crate::frame::FrameKind;
        assert!(matches!(
            produce_frame_kind(true, true, true),
            FrameKind::Initial
        ));
        assert!(matches!(
            produce_frame_kind(false, true, true),
            FrameKind::Resize
        ));
        assert!(matches!(
            produce_frame_kind(false, true, false),
            FrameKind::Input
        ));
        assert!(matches!(
            produce_frame_kind(false, false, false),
            FrameKind::Animation
        ));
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
    // frame_demand: fired lanes plus the riders
    // -----------------------------------------------------------------------

    #[test]
    fn a_clean_wake_has_no_demand() {
        assert!(frame_demand(FrameDemand::EMPTY, FrameRiders::default()).is_empty());
    }

    #[test]
    fn fired_lanes_are_demand() {
        let mut fired = FrameDemand::EMPTY;
        fired.insert(Lane::Paint);
        assert!(frame_demand(fired, FrameRiders::default()).contains(Lane::Paint));
    }

    #[test]
    fn each_rider_maps_to_the_lane_its_frame_needs() {
        let cases = [
            (
                FrameRiders {
                    input: true,
                    ..FrameRiders::default()
                },
                Lane::Rebuild,
            ),
            (
                FrameRiders {
                    pending_marks: true,
                    ..FrameRiders::default()
                },
                Lane::Rebuild,
            ),
            (
                FrameRiders {
                    geometry: true,
                    ..FrameRiders::default()
                },
                Lane::Layout,
            ),
            (
                FrameRiders {
                    present_retry: true,
                    ..FrameRiders::default()
                },
                Lane::Paint,
            ),
            (
                FrameRiders {
                    full_damage: true,
                    ..FrameRiders::default()
                },
                Lane::Paint,
            ),
            (
                FrameRiders {
                    present_mode: true,
                    ..FrameRiders::default()
                },
                Lane::Paint,
            ),
        ];
        for (riders, lane) in cases {
            assert!(
                frame_demand(FrameDemand::EMPTY, riders).contains(lane),
                "{riders:?}"
            );
        }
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

    // -----------------------------------------------------------------------
    // Producer-wake simulation: fired-lane demand against the REAL
    // scheduler + registry + consumed retry flag, sequenced exactly like
    // render_frame (ADR-047 rule 2, with the audit C4 retry interaction).
    // -----------------------------------------------------------------------

    use crate::animation::{AnimationClock, FakeAnimationClock};
    use crate::frame::{Activity, ControlFlow, FrameInfo};
    use crate::reactive::DirtyRegistry;
    use crate::scheduler::{FrameRegistration, SchedulerBinding};

    struct ProducerSim {
        binding: Arc<SchedulerBinding>,
        registry: Arc<DirtyRegistry>,
        present_retry: Arc<AtomicBool>,
        now: Instant,
        /// Whether the last wake fired a lane (`!FiredDemand::is_empty()`).
        #[cfg(feature = "metrics")]
        tick_fired: bool,
        /// The scheduler's redraw pings, for [`ProduceLoop`].
        #[cfg(feature = "metrics")]
        redraw_rx: mpsc::Receiver<()>,
    }

    fn producer_sim() -> ProducerSim {
        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let (tx, _redraw_rx) = mpsc::channel(16);
        let binding = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(binding.redraw_signal()));
        ProducerSim {
            binding,
            registry,
            present_retry: Arc::new(AtomicBool::new(false)),
            now: t0,
            #[cfg(feature = "metrics")]
            tick_fired: false,
            #[cfg(feature = "metrics")]
            redraw_rx: _redraw_rx,
        }
    }

    impl ProducerSim {
        /// A Spinner-shaped registration: Paint, passive and endless.
        fn start_passive_spinner(&self) -> FrameRegistration {
            self.binding
                .on_frame(Lane::Paint, Activity::Essential, None, |_: &FrameInfo| {
                    ControlFlow::Continue
                })
                .endless()
        }

        /// One producer wake at `at`, mirroring `render_frame`: fire the
        /// registry, consume the retry flag, derive the frame demand, and run
        /// the transitional re-arm. Returns `true` when the frame would record
        /// and publish.
        ///
        /// The neutrality golden built on this covers publish decisions only.
        /// Review covers where production places its instrumentation calls,
        /// and that `needs_render`, `last_frame_at` and `fresh_pointer_input`
        /// are unchanged.
        fn wake_at(&mut self, at: Instant, woke_for_input: bool) -> bool {
            self.now = at;
            let fired = self.binding.fire(
                &frame_info_at(0, at, Duration::from_millis(8), FrameKind::Animation),
                &FOREGROUND,
            );
            #[cfg(feature = "metrics")]
            {
                self.tick_fired = !fired.is_empty();
            }
            let riders = FrameRiders {
                input: woke_for_input,
                present_retry: self.present_retry.swap(false, Ordering::AcqRel),
                pending_marks: self.registry.has_dirty() || self.registry.has_layout_changed(),
                ..FrameRiders::default()
            };
            let publish = !frame_demand(fired.lanes, riders).is_empty();
            self.binding.recycle(fired);
            self.binding.end_frame();
            if publish {
                // A published frame consumes the registry, as the container's
                // rebuild, layout and paint passes do.
                let _ = self.registry.drain_all();
                let _ = self.registry.drain_layout_changed();
            }
            publish
        }
    }

    // -----------------------------------------------------------------------
    // Instrumentation neutrality (KUI v2 V0): the publish sequence of a
    // scripted wake series must be identical with FrameTimings recording on
    // and off. The golden is V1's fired-lane demand (see NEUTRALITY_GOLDEN).
    // -----------------------------------------------------------------------

    /// One scripted producer wake for the neutrality characterization.
    #[derive(Clone, Copy, Debug)]
    enum SimStep {
        /// Redraw or sleep wake with nothing pending.
        Clean,
        /// Event-channel (input) wake.
        Input,
        /// Render-thread present-retry ping.
        Retry,
        /// A lane request (`request_frame`).
        External,
        /// A targeted relayout request (`request_layout`).
        LayoutPass,
        /// A paint mark in the dirty registry.
        Mark,
    }

    /// The scripted wake series.
    const NEUTRALITY_SCRIPT: [SimStep; 12] = [
        SimStep::Clean,
        SimStep::Clean,
        SimStep::Input,
        SimStep::Clean,
        SimStep::Retry,
        SimStep::Clean,
        SimStep::External,
        SimStep::Clean,
        SimStep::LayoutPass,
        SimStep::Clean,
        SimStep::Mark,
        SimStep::Clean,
    ];

    /// Publish decisions for [`NEUTRALITY_SCRIPT`] under V1's fired-lane
    /// demand.
    ///
    /// Changed on purpose from V0's golden at 7a1aa154
    /// (`[true, false, true, false, …]`). V0 registered a passive ticker whose
    /// registration latched an external frame request, so the first `Clean`
    /// wake published. Under ADR-047 rule 2, registering is never demand: the
    /// V1 script registers nothing, and its first `Clean` wake is clean. Every
    /// other decision is unchanged. This pins that instrumentation leaves the
    /// V1 decisions alone.
    const NEUTRALITY_GOLDEN: [bool; 12] = [
        false, false, true, false, true, false, true, false, true, false, true, false,
    ];

    /// The instrumentation hook points of `WindowTask::run` and
    /// `render_frame`, replayed by [`ProducerSim::run_script`].
    trait WakeObserver {
        /// `run`: a wake was processed; `woke_for_input` classifies it.
        fn on_wake(&mut self, now: Instant, woke_for_input: bool);
        /// `render_frame`: the registry fired; `tick_fired` when the wake
        /// fired a lane (`!FiredDemand::is_empty()`).
        #[cfg(feature = "metrics")]
        fn on_tick(&mut self, tick_fired: bool);
        /// `render_frame`: the wake had empty demand and was clean-skipped.
        fn on_clean_skip(&mut self, now: Instant);
        /// `render_frame`: a frame was recorded and published.
        fn on_publish(&mut self, now: Instant);
    }

    /// Instrumentation off: every hook is a no-op.
    struct NoObserver;

    impl WakeObserver for NoObserver {
        fn on_wake(&mut self, _now: Instant, _woke_for_input: bool) {}
        #[cfg(feature = "metrics")]
        fn on_tick(&mut self, _tick_fired: bool) {}
        fn on_clean_skip(&mut self, _now: Instant) {}
        fn on_publish(&mut self, _now: Instant) {}
    }

    impl ProducerSim {
        /// One producer wake at `at`, calling `observer` at the points where
        /// `run` and `render_frame` call their instrumentation. A published
        /// frame has consumed the dirty registry (see [`Self::wake_at`])
        /// before the end-of-frame hooks, as `render_frame`'s passes do.
        fn observed_wake(
            &mut self,
            at: Instant,
            woke_for_input: bool,
            observer: &mut impl WakeObserver,
        ) -> bool {
            observer.on_wake(at, woke_for_input);
            let published = self.wake_at(at, woke_for_input);
            #[cfg(feature = "metrics")]
            observer.on_tick(self.tick_fired);
            if published {
                observer.on_publish(at);
            } else {
                observer.on_clean_skip(at);
            }
            published
        }

        /// Replay `script`, one [`Self::observed_wake`] 8 ms apart.
        fn run_script(
            &mut self,
            script: &[SimStep],
            observer: &mut impl WakeObserver,
        ) -> Vec<bool> {
            let mut decisions = Vec::with_capacity(script.len());
            for step in script {
                match step {
                    SimStep::Retry => {
                        self.present_retry.store(true, Ordering::Release);
                    }
                    SimStep::External => {
                        self.binding.request_frame(Lane::Rebuild);
                    }
                    SimStep::LayoutPass => {
                        self.binding
                            .request_layout(crate::interaction::ElementId::new());
                    }
                    SimStep::Mark => {
                        self.registry.mark_dirty_with_kind(
                            crate::interaction::ElementId::new(),
                            crate::component::DirtyKind::Paint,
                        );
                    }
                    SimStep::Clean | SimStep::Input => {}
                }
                let woke_for_input = matches!(step, SimStep::Input);
                let at = self.now + Duration::from_millis(8);
                decisions.push(self.observed_wake(at, woke_for_input, observer));
            }
            decisions
        }
    }

    #[test]
    fn instrumentation_neutral_publish_sequence_matches_golden() {
        let mut sim = producer_sim();
        assert_eq!(
            sim.run_script(&NEUTRALITY_SCRIPT, &mut NoObserver),
            NEUTRALITY_GOLDEN,
            "the produce/skip sequence is V1's fired-lane demand; instrumentation must not change it"
        );
    }

    /// STATE-13 at the producer: a passive Paint registration that fires
    /// every slot is demand on every wake. V0 clean-skipped it and froze the
    /// spinner.
    #[test]
    fn a_firing_paint_registration_publishes_every_wake() {
        let mut sim = producer_sim();
        let _spinner = sim.start_passive_spinner();
        let script = [
            SimStep::Clean,
            SimStep::Clean,
            SimStep::Clean,
            SimStep::Clean,
        ];
        assert_eq!(sim.run_script(&script, &mut NoObserver), [true; 4]);
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn ui_frame_timings_stamp_every_ui_stage_and_the_consumed_input() {
        use crate::metrics::InputSpan;
        use kui_frame::timings::{FrameStage, stamp_ns, timing_epoch};

        let base = timing_epoch() + Duration::from_secs(2);
        let ui = UiStageInstants {
            produce_start: base,
            rebuilt: base + Duration::from_micros(40),
            laid_out: base + Duration::from_micros(70),
            a11y_done: base + Duration::from_micros(75),
            recorded: base + Duration::from_micros(95),
        };
        let mut input = InputSpan::default();
        input.note(
            base - Duration::from_micros(600),
            base - Duration::from_micros(500),
        );

        let record = ui_frame_timings(9, 4, ui, input);

        assert_eq!(record.frame_id, 9);
        assert_eq!(record.slot_index, 4);
        assert_eq!(record.stamp(FrameStage::ProduceStart), Some(stamp_ns(base)));
        assert_eq!(
            record.stamp(FrameStage::Rebuilt),
            Some(stamp_ns(base + Duration::from_micros(40)))
        );
        assert_eq!(
            record.stamp(FrameStage::LaidOut),
            Some(stamp_ns(base + Duration::from_micros(70)))
        );
        assert_eq!(
            record.stamp(FrameStage::A11yDone),
            Some(stamp_ns(base + Duration::from_micros(75)))
        );
        assert_eq!(
            record.span_ns(FrameStage::ProduceStart, FrameStage::Recorded),
            Some(95_000)
        );
        assert_eq!(record.input_count, 1);
        assert_eq!(record.input_pickup_ns(), Some(100_000));
        assert_eq!(
            record.stamp(FrameStage::Published),
            None,
            "RenderThread::publish stamps Published"
        );
    }

    /// Instrumentation on: the hook points record into a real
    /// `WindowTimings` through the same helpers `WindowTask::run`,
    /// `process_event` and `render_frame` call, in the same order. The
    /// render thread's commit is deferred to the frame's present-call
    /// instant, so every note reaches the accountant in time order, as it
    /// does in production.
    #[cfg(feature = "metrics")]
    struct TimingsObserver {
        timings: Arc<crate::metrics::WindowTimings>,
        binding: Arc<SchedulerBinding>,
        registry: Arc<DirtyRegistry>,
        present_retry: Arc<AtomicBool>,
        input: crate::metrics::InputSpan,
        next_frame_id: u64,
        /// The last wake fired a lane (`!FiredDemand::is_empty()`).
        tick_fired: bool,
        /// Publish to `Queue::present` return.
        present_delay: Duration,
        /// Produce start to publish of the next published frame.
        ui_duration: Duration,
        /// Produced frames the render thread has not committed yet.
        in_flight: std::collections::VecDeque<kui_frame::timings::FrameTimings>,
        /// `run`'s became-due instant for the next wake.
        became_due_at: Option<Instant>,
    }

    #[cfg(feature = "metrics")]
    impl TimingsObserver {
        fn new(sim: &ProducerSim, frame_interval: Duration, present_delay: Duration) -> Self {
            Self {
                timings: Arc::new(crate::metrics::WindowTimings::new(
                    WindowSessionId::next(),
                    frame_interval,
                    64,
                )),
                binding: Arc::clone(&sim.binding),
                registry: Arc::clone(&sim.registry),
                present_retry: Arc::clone(&sim.present_retry),
                input: crate::metrics::InputSpan::default(),
                next_frame_id: 0,
                tick_fired: false,
                present_delay,
                ui_duration: Duration::ZERO,
                in_flight: std::collections::VecDeque::new(),
                became_due_at: None,
            }
        }

        /// `WindowTask::frame_content_pending_now` on the sim's state.
        fn content_pending(&self) -> bool {
            frame_content_pending(
                &self.binding,
                self.registry.has_dirty(),
                &self.present_retry,
                false,
            )
        }

        /// The render thread: commit every in-flight frame whose
        /// `Queue::present` returned by `until`.
        fn commit_presents_until(&mut self, until: Instant) {
            use kui_frame::timings::{FrameStage, stamp_ns};

            while self.in_flight.front().is_some_and(|record| {
                record.stamp(FrameStage::PresentCalled) <= Some(stamp_ns(until))
            }) {
                if let Some(record) = self.in_flight.pop_front() {
                    self.timings.commit_frame(record);
                }
            }
        }
    }

    #[cfg(feature = "metrics")]
    impl WakeObserver for TimingsObserver {
        fn on_wake(&mut self, now: Instant, woke_for_input: bool) {
            self.commit_presents_until(now);
            // `process_event`, inside the select arm: redraw-requesting input.
            if woke_for_input {
                record_input_demand(&self.timings, &mut self.input, now, now, false);
            }
            // `run`, after the select arm and the became-due check.
            let demand = WakeDemand {
                became_due_at: self.became_due_at.take(),
                content_pending: self.content_pending(),
                is_occluded: false,
            };
            record_producer_wake(&self.timings, &mut self.input, now, demand);
        }

        fn on_tick(&mut self, tick_fired: bool) {
            self.tick_fired = tick_fired;
        }

        fn on_clean_skip(&mut self, now: Instant) {
            record_clean_skip(&self.timings, &mut self.input, now);
        }

        fn on_publish(&mut self, now: Instant) {
            use kui_frame::timings::{FrameOutcome, FrameStage};

            self.next_frame_id += 1;
            let after_publish = now + self.ui_duration;
            let ui = UiStageInstants {
                produce_start: now,
                rebuilt: now,
                laid_out: now,
                a11y_done: now,
                recorded: after_publish,
            };
            // `stamp_ui_frame`, then the pending-content keep-alive after the
            // post-frame re-arm at the end of the publish path.
            let mut record = record_produced_frame(
                &self.timings,
                self.next_frame_id,
                ui,
                &mut self.input,
                self.tick_fired,
            );
            record_post_frame_demand(
                &self.timings,
                after_publish,
                self.tick_fired,
                self.content_pending(),
                self.binding.has_scheduled_frame(),
            );
            record.set_stamp(
                FrameStage::PresentCalled,
                after_publish + self.present_delay,
            );
            record.outcome = FrameOutcome::Submitted;
            record.set_presented_lower_bound();
            self.in_flight.push_back(record);
        }
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn instrumentation_neutral_with_frame_timings_recording() {
        // Pin the stamp epoch before any instant the script produces.
        let _ = kui_frame::timings::timing_epoch();
        let mut plain = producer_sim();
        let without = plain.run_script(&NEUTRALITY_SCRIPT, &mut NoObserver);

        let mut instrumented = producer_sim();
        let mut observer = TimingsObserver::new(
            &instrumented,
            Duration::from_millis(8),
            Duration::from_millis(1),
        );
        let with = instrumented.run_script(&NEUTRALITY_SCRIPT, &mut observer);
        observer.commit_presents_until(instrumented.now + Duration::from_secs(1));

        assert_eq!(
            with, without,
            "recording FrameTimings must not change any publish decision"
        );
        assert_eq!(with, NEUTRALITY_GOLDEN);
        assert_eq!(
            instrumented.binding.has_scheduled_frame(),
            plain.binding.has_scheduled_frame()
        );
        let publishes = with.iter().filter(|published| **published).count() as u64;
        assert_eq!(
            observer.timings.ring().total_committed(),
            publishes,
            "the observer really recorded every published frame"
        );
    }

    /// The demand probe reads riders, requests and firing registrations
    /// without consuming any of them.
    #[cfg(feature = "metrics")]
    #[test]
    fn frame_content_probe_reads_demand_without_consuming_it() {
        let sim = producer_sim();
        let content = |sim: &ProducerSim| {
            frame_content_pending(
                &sim.binding,
                sim.registry.has_dirty(),
                &sim.present_retry,
                false,
            )
        };
        assert!(!content(&sim), "a fresh window has no content");
        sim.binding.request_frame(Lane::Rebuild);
        assert!(content(&sim), "a lane request is content");
        assert!(
            sim.binding.has_pending_requests(),
            "the probe must not consume the request"
        );
        let _ = sim.binding.fire_at(sim.now);
        assert!(!content(&sim));
        sim.present_retry.store(true, Ordering::Release);
        assert!(content(&sim));
        assert!(
            sim.present_retry.load(Ordering::Acquire),
            "retry not consumed"
        );
        sim.present_retry.store(false, Ordering::Release);
        assert!(frame_content_pending(
            &sim.binding,
            false,
            &sim.present_retry,
            true
        ));
        let _spinner = sim.start_passive_spinner();
        assert!(
            content(&sim),
            "a firing registration is content (STATE-13 closed)"
        );
    }

    /// A 120 Hz link-slot hub for the helper tests.
    #[cfg(feature = "metrics")]
    fn slot_hub() -> crate::metrics::WindowTimings {
        crate::metrics::WindowTimings::new(WindowSessionId::next(), HZ120, 16)
    }

    /// The render thread: `record` reached `Queue::present` at `at`.
    #[cfg(feature = "metrics")]
    fn commit_presented(
        timings: &crate::metrics::WindowTimings,
        mut record: kui_frame::timings::FrameTimings,
        at: Instant,
    ) {
        use kui_frame::timings::{FrameOutcome, FrameStage};

        record.set_stamp(FrameStage::PresentCalled, at);
        record.outcome = FrameOutcome::Submitted;
        record.set_presented_lower_bound();
        timings.commit_frame(record);
    }

    /// Every UI stage of a frame at `at` (a zero-length frame).
    #[cfg(feature = "metrics")]
    const fn ui_at(at: Instant) -> UiStageInstants {
        UiStageInstants {
            produce_start: at,
            rebuilt: at,
            laid_out: at,
            a11y_done: at,
            recorded: at,
        }
    }

    /// A lane whose tick produced content keeps demand from the frame's
    /// start, so the slots a 30 ms frame spans stay demanded, until the
    /// publish when no frame is scheduled after it; content already pending
    /// is demand only from the publish; a passive lane keeps none.
    #[cfg(feature = "metrics")]
    #[test]
    fn keep_alive_notes_a_continuing_lane_from_the_frame_start() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let demanded_slots = |tick_fired, content_pending, frame_scheduled| {
            let timings = slot_hub();
            let mut input = crate::metrics::InputSpan::default();
            let after_publish = base + Duration::from_millis(30);
            let _ = record_produced_frame(&timings, 1, ui_at(base), &mut input, tick_fired);
            record_post_frame_demand(
                &timings,
                after_publish,
                tick_fired,
                content_pending,
                frame_scheduled,
            );
            // Slots 0-4 close: the produce slot, the two the frame spans,
            // the publish slot and the one after it.
            timings
                .link_slot_counters(after_publish + HZ120 * 4)
                .slots_demanded
        };
        assert_eq!(demanded_slots(true, false, true), 5, "a paint-marking lane");
        assert_eq!(
            demanded_slots(true, false, false),
            4,
            "a lane no wake follows ends at the publish slot"
        );
        assert_eq!(
            demanded_slots(true, true, false),
            5,
            "pending content keeps it"
        );
        assert_eq!(demanded_slots(false, false, true), 1, "a passive lane");
        assert_eq!(
            demanded_slots(false, true, true),
            3,
            "pending content counts from the publish slot"
        );
    }

    /// `run`'s became-due check notes demand from the registration's due
    /// instant, not from the late wake that served it: the slot the wake
    /// overslept into counts as missed.
    #[cfg(feature = "metrics")]
    #[test]
    fn became_due_demand_counts_from_the_due_instant() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let missed = |became_due_at| {
            let timings = slot_hub();
            let mut input = crate::metrics::InputSpan::default();
            let idle = WakeDemand {
                became_due_at: None,
                content_pending: false,
                is_occluded: false,
            };
            record_producer_wake(&timings, &mut input, base, idle);
            let wake = base + HZ120 * 11 / 5;
            let demand = WakeDemand {
                became_due_at,
                ..idle
            };
            record_producer_wake(&timings, &mut input, wake, demand);
            let record = record_produced_frame(&timings, 1, ui_at(wake), &mut input, false);
            commit_presented(&timings, record, wake + Duration::from_millis(1));
            timings.link_slot_counters(wake + HZ120 * 5).slots_missed
        };
        // Due in slot 1, served by a wake in slot 2.
        assert_eq!(missed(Some(base + HZ120 * 19 / 10)), 1);
        assert_eq!(missed(None), 0);
    }

    /// An occluded wake clears demand: a window covered mid-animation does
    /// not count its occluded slots as missed.
    #[cfg(feature = "metrics")]
    #[test]
    fn an_occluded_wake_clears_demand() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let missed = |is_occluded| {
            let timings = slot_hub();
            let mut input = crate::metrics::InputSpan::default();
            let record = record_produced_frame(&timings, 1, ui_at(base), &mut input, true);
            commit_presented(&timings, record, base + HZ120 / 2);
            let demand = WakeDemand {
                became_due_at: None,
                content_pending: false,
                is_occluded,
            };
            record_producer_wake(&timings, &mut input, base + HZ120 * 9 / 10, demand);
            timings.link_slot_counters(base + HZ120 * 50).slots_missed
        };
        assert_eq!(missed(true), 0);
        assert_eq!(missed(false), 47, "uncovered, the animation misses on");
    }

    /// Input consumed while occluded, or just before the window was covered,
    /// never rides the un-occlusion frame: its latency would be the whole
    /// occlusion. Input consumed while occluded is not demand either.
    #[cfg(feature = "metrics")]
    #[test]
    fn input_consumed_around_an_occlusion_does_not_ride_the_next_frame() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let timings = slot_hub();
        let mut input = crate::metrics::InputSpan::default();
        let occluded = WakeDemand {
            became_due_at: None,
            content_pending: false,
            is_occluded: true,
        };
        // A key lands, then the window is covered in the same batch.
        record_input_demand(&timings, &mut input, base, base, false);
        assert_eq!(input.count(), 1);
        record_producer_wake(&timings, &mut input, base, occluded);
        assert!(input.is_empty(), "the occluded wake drops consumed input");

        // A key lands while covered.
        let covered = base + Duration::from_secs(1);
        record_input_demand(&timings, &mut input, covered, covered, true);
        assert!(input.is_empty(), "input consumed while occluded is dropped");
        record_producer_wake(&timings, &mut input, covered, occluded);

        // Uncovered 1.9 s later: the frame carries no stale input.
        let uncovered = base + Duration::from_millis(1_900);
        let content = WakeDemand {
            became_due_at: None,
            content_pending: true,
            is_occluded: false,
        };
        record_producer_wake(&timings, &mut input, uncovered, content);
        let record = record_produced_frame(&timings, 1, ui_at(uncovered), &mut input, false);
        assert_eq!(record.input_count, 0);
        commit_presented(&timings, record, uncovered + Duration::from_millis(1));
        assert_eq!(timings.input_latency().frames_with_input, 0);
        let counters = timings.link_slot_counters(uncovered + HZ120 * 5);
        assert_eq!(
            counters.slots_demanded, 2,
            "the key before the cover and the uncovered frame, nothing while covered: {counters:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Link-slot acceptance on the real two-wake produce loop (KUI v2 V0).
    //
    // Production wakes twice per frame: the scheduler's post-frame re-arm
    // (`end_frame`) pings the window's redraw channel right after every
    // produced or skipped frame (the redraw arm; rate-capped, so it renders
    // nothing), and the rate-cap sleep wake then renders. Each attempt below
    // replays both wakes through the production helpers.
    // -----------------------------------------------------------------------

    /// Render-frame end to the redraw-arm wake the re-arm ping causes.
    #[cfg(feature = "metrics")]
    const REDRAW_ARM_LAG: Duration = Duration::from_micros(350);

    #[cfg(feature = "metrics")]
    impl ProducerSim {
        /// One produce attempt at `start` (the rate-cap sleep wake and its
        /// render), then the redraw-arm wake when a frame is scheduled.
        fn two_wake_attempt(
            &mut self,
            observer: &mut TimingsObserver,
            start: Instant,
            woke_for_input: bool,
        ) -> bool {
            let published = self.observed_wake(start, woke_for_input, observer);
            if self.binding.has_scheduled_frame() {
                observer.on_wake(start + observer.ui_duration + REDRAW_ARM_LAG, false);
            }
            published
        }

        /// A PulseOpacity-shaped registration: Paint, marking paint on every
        /// firing.
        fn start_marking_ticker(&self) -> FrameRegistration {
            let registry = Arc::clone(&self.registry);
            let id = crate::interaction::ElementId::new();
            self.binding
                .on_frame(
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    move |_: &FrameInfo| {
                        registry.mark_dirty_with_kind(id, crate::component::DirtyKind::Paint);
                        ControlFlow::Continue
                    },
                )
                .endless()
        }
    }

    /// `run`'s produce loop around [`ProducerSim::observed_wake`]: the
    /// `select!` over the scheduler's redraw pings, data publishes and the
    /// rate-cap sleep (tokio rounds each deadline up to a whole millisecond),
    /// the became-due check, and `may_render`. It calls the real
    /// `produce_wake` and `may_render`.
    #[cfg(feature = "metrics")]
    struct ProduceLoop {
        sim: ProducerSim,
        observer: TimingsObserver,
        base: Instant,
        now: Instant,
        needs_render: bool,
        last_frame_at: Instant,
        /// Data publishes from another thread, in time order.
        publishes: std::collections::VecDeque<Instant>,
        sleep_until: Option<Instant>,
        at_loop_top: bool,
        frames_published: u32,
    }

    #[cfg(feature = "metrics")]
    impl ProduceLoop {
        /// Timer-fire to task-wake latency, and redraw-ping to wake lag.
        const WAKE_LATENCY: Duration = Duration::from_micros(150);
        const PING_LAG: Duration = Duration::from_micros(30);

        fn new(sim: ProducerSim, base: Instant) -> Self {
            let mut observer = TimingsObserver::new(&sim, HZ120, Duration::from_micros(700));
            observer.ui_duration = Duration::from_micros(700);
            // Anchor the slot grid at `base`.
            let _ = observer.timings.link_slot_counters(base);
            Self {
                sim,
                observer,
                base,
                now: base,
                needs_render: false,
                last_frame_at: base - Duration::from_secs(1),
                publishes: std::collections::VecDeque::new(),
                sleep_until: None,
                at_loop_top: true,
                frames_published: 0,
            }
        }

        fn timer_wake(&self, deadline: Instant) -> Instant {
            let millis = deadline
                .saturating_duration_since(self.base)
                .as_nanos()
                .div_ceil(1_000_000);
            self.base
                + Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
                + Self::WAKE_LATENCY
        }

        /// The redraw arm: drain the queued pings.
        fn take_pings(&mut self) -> bool {
            let mut pinged = false;
            while self.sim.redraw_rx.try_recv().is_ok() {
                pinged = true;
            }
            if pinged {
                self.now += Self::PING_LAG;
                self.needs_render = true;
            }
            pinged
        }

        fn run_until(&mut self, until: Instant) {
            loop {
                if self.at_loop_top {
                    let next_due_at = if self.needs_render {
                        None
                    } else {
                        self.sim.binding.next_wake()
                    };
                    let now = self.now;
                    self.sleep_until = produce_wake(
                        now,
                        self.needs_render,
                        false,
                        self.last_frame_at,
                        HZ120,
                        next_due_at,
                    )
                    .map(|sleep| self.timer_wake(now + sleep));
                    self.at_loop_top = false;
                }
                if !self.take_pings() {
                    let publish = self.publishes.front().map(|at| (*at).max(self.now));
                    let wake = match (publish, self.sleep_until) {
                        (Some(publish), Some(sleep)) => publish.min(sleep),
                        (Some(publish), None) => publish,
                        (None, Some(sleep)) => sleep,
                        (None, None) => break,
                    };
                    if wake > until {
                        break;
                    }
                    self.now = wake;
                    if publish == Some(wake) {
                        // Another thread publishes: its mark pings only a
                        // clean window with no frame scheduled.
                        self.publishes.pop_front();
                        self.sim
                            .registry
                            .mark_dirty(crate::interaction::ElementId::new());
                        if !self.take_pings() {
                            continue;
                        }
                    }
                }
                if !self.needs_render
                    && let Some(due) = self.sim.binding.next_wake()
                    && self.now >= due
                {
                    self.needs_render = true;
                    self.observer.became_due_at = Some(due);
                }
                if self.needs_render && may_render(self.now, self.last_frame_at, HZ120, false) {
                    let start = self.now;
                    if self.sim.observed_wake(start, false, &mut self.observer) {
                        self.frames_published += 1;
                        self.now = start + self.observer.ui_duration;
                    }
                    self.needs_render = false;
                    self.last_frame_at = self.now;
                } else {
                    self.observer.on_wake(self.now, false);
                }
                self.at_loop_top = true;
            }
            self.now = self.now.max(until);
        }

        fn counters_at(&mut self, at: Instant) -> crate::metrics::LinkSlotCounters {
            self.observer.commit_presents_until(at);
            self.observer.timings.link_slot_counters(at)
        }
    }

    /// Instants of a Poisson process of `rate` per second over
    /// `[from, to)`, from a fixed seed.
    #[cfg(feature = "metrics")]
    fn poisson_instants(from: Instant, to: Instant, rate: f64, seed: u64) -> Vec<Instant> {
        let mut state = seed;
        let mut at = from;
        let mut instants = Vec::new();
        loop {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let uniform = ((state >> 11) as f64 + 1.0) / ((1_u64 << 53) as f64 + 1.0);
            at += Duration::from_secs_f64(-uniform.ln() / rate);
            if at >= to {
                return instants;
            }
            instants.push(at);
        }
    }

    /// A lane whose last tick runs on a registry a data publish already
    /// dirtied: the tick's mark does not notify, the ticker has auto-stopped,
    /// nothing re-arms, and the loop parks. The lane's demand must end with
    /// its last frame instead of holding through the idle second after it.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_release_a_lane_that_ends_without_a_re_arm() {
        use std::sync::atomic::AtomicU32;

        for publish_before_last_tick in [false, true] {
            let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
            let mut sim = producer_sim();
            let registry = Arc::clone(&sim.registry);
            let id = crate::interaction::ElementId::new();
            let ticks_fired = Arc::new(AtomicU32::new(0));
            let frames = 10_u32;
            let _animation = sim.binding.on_frame(
                Lane::Paint,
                Activity::Essential,
                None,
                move |_: &FrameInfo| {
                    registry.mark_dirty_with_kind(id, crate::component::DirtyKind::Paint);
                    if ticks_fired.fetch_add(1, Ordering::Relaxed) + 1 >= frames {
                        ControlFlow::Break
                    } else {
                        ControlFlow::Continue
                    }
                },
            );
            let mut observer = TimingsObserver::new(&sim, HZ120, HZ120);
            for frame in 0..frames {
                if publish_before_last_tick && frame == frames - 1 {
                    // A data publish between the redraw-arm wake and the
                    // rate-cap wake.
                    sim.registry
                        .mark_dirty(crate::interaction::ElementId::new());
                }
                assert!(sim.two_wake_attempt(&mut observer, base + HZ120 * frame, false));
            }
            let rearmed = sim.binding.has_scheduled_frame();
            assert_eq!(
                rearmed, !publish_before_last_tick,
                "the last tick's own mark notifies only on a clean registry"
            );
            if rearmed {
                // The queued ping's rate-cap wake clean-skips.
                assert!(!sim.two_wake_attempt(&mut observer, base + HZ120 * frames, false));
            }
            // Otherwise no ping is queued, and the loop parks.
            let end = base + HZ120 * frames + Duration::from_secs(1);
            observer.commit_presents_until(end);
            let counters = observer.timings.link_slot_counters(end);
            assert_eq!(counters.frames_presented, u64::from(frames));
            assert_eq!(
                counters.slots_missed, 0,
                "publish before the last tick: {publish_before_last_tick}: {counters:?}"
            );
        }
    }

    /// A 10 Hz paint-marking throttled ticker (a blink shape) under a data
    /// feed, through the produce loop for 10 s.
    #[cfg(feature = "metrics")]
    fn throttled_marking_ticker_scene(
        feed_per_second: f64,
    ) -> (crate::metrics::LinkSlotCounters, u32) {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let sim = producer_sim();
        let registry = Arc::clone(&sim.registry);
        let id = crate::interaction::ElementId::new();
        let _blink = sim
            .binding
            .on_frame(
                Lane::Paint,
                Activity::Essential,
                None,
                move |info: &FrameInfo| {
                    registry.mark_dirty_with_kind(id, crate::component::DirtyKind::Paint);
                    ControlFlow::WaitUntil(info.begin + Duration::from_millis(100))
                },
            )
            .endless();
        let mut model = ProduceLoop::new(sim, base);
        let end = base + Duration::from_secs(10);
        if feed_per_second > 0.0 {
            model.publishes = poisson_instants(
                base + Duration::from_millis(2),
                end,
                feed_per_second,
                0x5EED,
            )
            .into();
        }
        model.run_until(end);
        let frames = model.frames_published;
        (model.counters_at(end), frames)
    }

    /// A 10 Hz paint-marking throttled ticker reads about 3.2 spurious misses
    /// a second (see the known errors), and a 20/s data feed must not hold
    /// its lane ends. A publish that dirties the registry before a firing
    /// leaves the firing's tick silent, so no wake follows to clean-skip its
    /// lane: the lane is released at the publish instead of held to the next
    /// firing.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_bound_a_throttled_marking_ticker_under_a_feed() {
        let (alone, frames) = throttled_marking_ticker_scene(0.0);
        assert_eq!(frames, 100, "one frame per firing");
        assert!(
            alone.slots_missed <= 32,
            "about 3.2 spurious misses a second over 10 s: {alone:?}"
        );
        let (fed, _) = throttled_marking_ticker_scene(20.0);
        // 31 with this seed. Before the lane release the feed read 51. An
        // absolute bound: comparing with `alone` held with no margin only
        // because this seed and phase happen to line up (31 against 31).
        assert!(
            fed.slots_missed <= 36,
            "the feed holds no lane ends: fed {fed:?}, alone {alone:?}"
        );
    }

    /// (a) PERF-01: a paint-marking ticker produced every 10.29 ms on the
    /// 8.333 ms grid (97.2 fps), each frame presented one refresh later. The
    /// slot the producer steps over is demanded and never presented.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_read_the_perf_01_cadence_as_missed_refreshes() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let mut sim = producer_sim();
        let _pulse = sim.start_marking_ticker();
        let mut observer = TimingsObserver::new(&sim, HZ120, HZ120);
        let period = Duration::from_micros(10_290);
        let frames = 200_u32;
        for frame in 0..frames {
            assert!(
                sim.two_wake_attempt(&mut observer, base + period * frame, false),
                "every paint-marking tick publishes"
            );
        }
        let end = base + period * frames;
        observer.commit_presents_until(end);
        let counters = observer.timings.link_slot_counters(end);
        let missed = counters.slots_missed as f64 / counters.slots_closed as f64;
        assert!(
            (0.15..=0.23).contains(&missed),
            "PERF-01 misses about 19% of slots, got {missed:.3}: {counters:?}"
        );
        assert_eq!(counters.frames_produced, u64::from(frames));
        assert_eq!(counters.late_presents, 0);
    }

    /// PERF-01 under a data feed: the 10.29 ms paint-marking pulse while a
    /// feed thread publishes about 54 times a second. A publish between
    /// wakes leaves the registry dirty before the pulse's tick, which must
    /// not hide the tick's own content from the keep-alive.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_read_a_fed_perf_01_cadence_as_missed_refreshes() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let mut sim = producer_sim();
        let _pulse = sim.start_marking_ticker();
        let mut observer = TimingsObserver::new(&sim, HZ120, HZ120);
        let period = Duration::from_micros(10_290);
        let feed_period = Duration::from_nanos(1_000_000_000 / 54);
        let feed_element = crate::interaction::ElementId::new();
        let mut next_publish = base + Duration::from_millis(5);
        let frames = 200_u32;
        let mut fed_frames = 0_u32;
        for frame in 0..frames {
            let start = base + period * frame;
            let mut fed = false;
            while next_publish < start {
                sim.registry.mark_dirty(feed_element);
                next_publish += feed_period;
                fed = true;
            }
            fed_frames += u32::from(fed);
            assert!(sim.two_wake_attempt(&mut observer, start, false));
        }
        assert!(
            fed_frames > frames / 3,
            "the feed dirties the registry before many ticks: {fed_frames}"
        );
        let end = base + period * frames;
        observer.commit_presents_until(end);
        let counters = observer.timings.link_slot_counters(end);
        let missed = counters.slots_missed as f64 / counters.slots_closed as f64;
        assert!(
            (0.15..=0.23).contains(&missed),
            "a fed PERF-01 still misses about 19% of slots, got {missed:.3}: {counters:?}"
        );
    }

    /// (b) STATE-13 closed. V0 clean-skipped every wake of a passive spinner
    /// and presented nothing. Under fired-lane demand the spinner's firing is
    /// Paint demand, so every attempt publishes.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_read_a_fired_spinner_as_produced_frames() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let mut sim = producer_sim();
        let _spinner = sim.start_passive_spinner();
        let mut observer = TimingsObserver::new(&sim, HZ120, HZ120);
        let period = Duration::from_millis(11);
        let attempts = 181_u32;
        for attempt in 0..attempts {
            assert!(
                sim.two_wake_attempt(&mut observer, base + period * attempt, false),
                "every spinner wake publishes"
            );
        }
        let end = base + period * attempts;
        observer.commit_presents_until(end);
        let counters = observer.timings.link_slot_counters(end);
        assert_eq!(counters.frames_produced, u64::from(attempts));
        assert_eq!(counters.slots_clean_skipped, 0, "{counters:?}");
    }

    /// A steady 120 Hz paint-marking producer whose frame 30 spends `hitch`
    /// in the UI thread. Frames start mid-slot, each presents one refresh
    /// after its publish, and the rate cap starts the next frame one refresh
    /// after the publish. Returns the link-slot counters and ADR-047's count
    /// from the injected presents: a present interval of at least 1.5T while
    /// demand is active repeats round(interval / T) - 1 refreshes.
    #[cfg(feature = "metrics")]
    fn hitch_scenario(hitch: Duration) -> (crate::metrics::LinkSlotCounters, u64) {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let mut sim = producer_sim();
        let _pulse = sim.start_marking_ticker();
        let mut observer = TimingsObserver::new(&sim, HZ120, HZ120);
        // Anchor the slot grid half a slot before the first frame.
        observer.on_wake(base, false);
        let mut start = base + HZ120 / 2;
        let mut presents = Vec::new();
        for frame in 0..60 {
            observer.ui_duration = if frame == 30 { hitch } else { Duration::ZERO };
            assert!(sim.two_wake_attempt(&mut observer, start, false));
            let after_publish = start + observer.ui_duration;
            presents.push(after_publish + HZ120);
            start = after_publish + HZ120;
        }
        let last_present = presents[presents.len() - 1];
        observer.commit_presents_until(last_present);
        let period = HZ120.as_nanos();
        let adr_missed = presents
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .filter(|interval| *interval >= HZ120 * 3 / 2)
            .map(|interval| ((interval.as_nanos() + period / 2) / period) as u64 - 1)
            .sum();
        (
            observer.timings.link_slot_counters(last_present),
            adr_missed,
        )
    }

    /// A long UI frame repeats every refresh it spans, and the link slots
    /// count each one. The accountant attributes a present to its produce
    /// slot, so the long frame's own slot also reads missed: its present
    /// lands after that slot closed, which `late_presents` records.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_count_every_refresh_a_long_frame_repeats() {
        for (hitch, expected_adr) in [
            (Duration::from_millis(30), 4),
            (Duration::from_millis(100), 12),
        ] {
            let (counters, adr_missed) = hitch_scenario(hitch);
            assert_eq!(adr_missed, expected_adr, "{hitch:?}: ADR-047 count");
            assert_eq!(counters.late_presents, 1, "{hitch:?}: {counters:?}");
            assert_eq!(
                counters.slots_missed,
                adr_missed + counters.late_presents,
                "{hitch:?}: every repeated refresh plus the long frame's own slot: {counters:?}"
            );
        }
    }

    /// (c) A paint-marking ticker produced exactly once per slot misses
    /// nothing. The counters are read at the last present, before the slots
    /// after the last frame close.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_read_a_steady_120_hz_producer_as_missing_nothing() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let mut sim = producer_sim();
        let _pulse = sim.start_marking_ticker();
        let mut observer = TimingsObserver::new(&sim, HZ120, HZ120);
        let frames = 240_u32;
        for frame in 0..frames {
            assert!(sim.two_wake_attempt(&mut observer, base + HZ120 * frame, false));
        }
        let last_present = base + HZ120 * frames;
        observer.commit_presents_until(last_present);
        let counters = observer.timings.link_slot_counters(last_present);
        assert_eq!(
            counters.slots_closed,
            u64::from(frames) - crate::metrics::SLOT_CLOSE_LAG,
            "only the last two frames' slots are still open: {counters:?}"
        );
        assert_eq!(counters.slots_missed, 0, "{counters:?}");
        assert_eq!(counters.frames_presented, u64::from(frames));
        assert_eq!(counters.over_produced_frames, 0);
    }

    /// (d) Idle: event wakes that request no redraw demand nothing.
    #[cfg(feature = "metrics")]
    #[test]
    fn link_slots_read_an_idle_window_as_demanding_nothing() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let sim = producer_sim();
        let mut observer = TimingsObserver::new(&sim, HZ120, HZ120);
        for wake in 0..20_u32 {
            observer.on_wake(base + Duration::from_millis(50) * wake, false);
        }
        let counters = observer
            .timings
            .link_slot_counters(base + Duration::from_secs(2));
        assert_eq!(counters.wakes, 20);
        assert!(counters.slots_closed > 200, "{counters:?}");
        assert_eq!(counters.slots_demanded, 0);
        assert_eq!(counters.slots_missed, 0);
        assert_eq!(counters.frames_produced, 0);
    }

    #[test]
    fn drain_pending_redraws_counts_and_clears_queued_requests() {
        let (tx, mut rx) = mpsc::channel(4);
        tx.try_send(()).expect("first redraw should queue");
        tx.try_send(()).expect("second redraw should queue");

        assert_eq!(drain_pending_redraws(&mut rx), 2);
        assert_eq!(drain_pending_redraws(&mut rx), 0);
    }

    // The post-present damage lifecycle (clear on present / retain on skip)
    // moved to `Compositor::on_frame_submitted` and is tested there; the
    // window task no longer sees the surface status. The UI thread's only
    // remaining post-frame duty is the anti-spin `needs_render = false`,
    // now applied unconditionally after `publish` in `render_frame` (the OS
    // re-arms us on the next event). What remains UI-testable is which
    // render-thread mutations ride a given snapshot.

    #[test]
    fn resize_suppresses_standalone_full_damage_on_the_snapshot() {
        // A resize already forces full damage on the render thread via
        // `Compositor::resize`; a standalone `force_full_damage` riding the
        // same frame would be redundant, so it is suppressed.
        assert_eq!(
            full_damage_to_ride(true, Some(FullDamageReason::InitialFrame)),
            None,
            "resize already full-damages; don't double-mark",
        );
    }

    #[test]
    fn unocclude_full_damage_rides_when_no_resize() {
        // With no resize on the frame, the staged un-occlude full-damage
        // cause must ride the snapshot so the stale back buffer repaints.
        assert_eq!(
            full_damage_to_ride(false, Some(FullDamageReason::InitialFrame)),
            Some(FullDamageReason::InitialFrame),
        );
        // No resize, nothing staged → ordinary incremental frame.
        assert_eq!(full_damage_to_ride(false, None), None);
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

    /// Regression test for the macOS "frozen cursor" bug: while a
    /// [`crate::interaction::PointerSession`] is active we must not call
    /// `winit::Window::set_cursor_grab` on macOS, because winit only
    /// supports [`winit::window::CursorGrabMode::Locked`] there. `Locked`
    /// pins the cursor to a fixed position (FPS-camera semantics), which
    /// visually freezes the cursor mid-drag. AppKit already delivers
    /// `mouseDragged:` past the window edge while a button is held, so
    /// no OS-level grab is needed on macOS.
    #[test]
    fn platform_supports_confined_grab_excludes_macos() {
        // Compile-time invariant: on macOS, the function returns false so
        // `apply_pointer_grab_if_changed` short-circuits before reaching
        // `set_cursor_grab`. Everywhere else, the function returns true
        // and we attempt `Confined` (with a logged warning on Wayland
        // where it fails — and explicitly no `Locked` fallback).
        assert_eq!(
            WindowTask::platform_supports_confined_grab(),
            !cfg!(target_os = "macos"),
        );
    }
}
