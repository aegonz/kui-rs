//! Winit event loop handler implementation.
//!
//! This module provides [`AppHandler`], which implements winit's
//! [`ApplicationHandler`] trait to process OS events and manage windows.
//!
//! # Architecture
//!
//! The main thread ONLY handles event routing. All rendering happens
//! off it: each window's loop runs on a UI thread of its own.
//!
//! ```text
//! Main Thread (winit)                    UI Threads (one per window)
//! ┌─────────────────────┐               ┌─────────────────────┐
//! │ AppHandler          │               │ WindowTask (per win)│
//! │                     │               │                     │
//! │ event_tx.send() ────────────────►   │ event_rx.try_recv() │
//! │ (fire & forget)     │               │ handle_input()      │
//! │                     │               │ rebuild/layout      │
//! │ Never blocks on     │               │ render_primitives() │
//! │ rendering           │               │ present()           │
//! └─────────────────────┘               └─────────────────────┘
//! ```

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate};
use rustc_hash::FxHashMap;

/// One entry in [`App`](super::App)'s root-environment installer list.
///
/// Carries a runtime [`TypeId`] alongside an `Arc`-shared value so the same
/// instance can be installed into every new window's root environment
/// without cloning the underlying data.
#[derive(Clone)]
pub struct EnvEntry {
    /// `TypeId::of::<T>()` for the value being installed.
    pub type_id: TypeId,
    /// `Arc<T>` upcast to `Arc<dyn Any + Send + Sync>`.
    pub value: Arc<dyn Any + Send + Sync>,
}
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{Ime, StartCause, WindowEvent as WinitWindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::monitor::MonitorHandle;
use winit::window::{Fullscreen, UserAttentionType, Window, WindowAttributes};

use super::event_clock::{EventClock, OsInputKind};
use super::host_calls::{HostCallCell, HostCallSink, make_host_calls, make_owed_host_calls};
use super::render_thread::FirstPresentHold;
use super::ui_thread::{UI_THREAD_EXIT_TIMEOUT, UiThread, UiThreads};
use super::wake::{WakeReason, WakeSlot};
use super::window_task::{WindowTask, WindowTaskConfig};
use crate::accessibility::AccessKitWinitAdapter;
use crate::component::{
    EventTimestamp, InputEvent, PointerGestureEvent, PointerGesturePhase, PointerSignalEvent,
};
use crate::environment::{SystemColorScheme, ThemeMode};
use crate::event::wake_queue::{HostClosed, HostWaker};
use crate::event::{
    AppCommand, AppCommandTx, AppControlEvent, ControlChannelsTx, MOMENTUM_PHASE_HANDOFF_WINDOW,
    PointerMomentumEvent, PointerMomentumPhase, QueueWaker, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind, WindowEvent, WindowGeometry, create_window_channel,
};
use crate::graphics::{GraphicsContext, WindowSurface};
use crate::input::{
    Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey, ScrollDelta,
};
use crate::layout::Size;
use crate::lifecycle::RuntimeContext;
use crate::platform::OsActivityCell;
use crate::style::Color;
use crate::view_host::ViewContainer;
use crate::window::{
    DisplayInfo, OpenWindowResponse, SharedWindowSessionStore, WindowController, WindowDisplay,
    WindowEntry, WindowError, WindowHandle, WindowId, WindowInstancePolicy, WindowManager,
    WindowMonitorIdentity, WindowOpenRequest, WindowPhysicalPosition, WindowPhysicalSize,
    WindowPosition, WindowPresentation, WindowSceneDefinition, WindowSessionChangeHandler,
    WindowSessionId, WindowSessionState, cache_display_info,
};

/// The user event that wakes the winit host (H01).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostWake {
    /// Host commands are queued; drain them.
    Commands,
    /// An OS notification may have changed the activity flags; read them
    /// and, on a change, wake every window's loop.
    OsActivity,
    /// The window's UI thread unwound (its death notice, H07 cut 1): close
    /// the window.
    UiThreadDied(WindowId),
    /// Window `.0`'s UI thread wrote host calls (cursor, pointer grab,
    /// IME): take them and make them on this thread.
    HostCalls(WindowId),
}

impl HostWaker for EventLoopProxy<HostWake> {
    fn wake(&self) -> Result<(), HostClosed> {
        self.send_event(HostWake::Commands).map_err(|_| HostClosed)
    }
}

impl HostCallSink for EventLoopProxy<HostWake> {
    fn queue(&self, id: WindowId) {
        // Queues the wake and returns. A host that has exited has closed
        // its windows, so their calls go with them.
        let _ = self.send_event(HostWake::HostCalls(id));
    }
}

/// Main event handler implementing winit's application handler trait.
///
/// `AppHandler` is minimal - it only routes events to window tasks.
/// All rendering happens off the main thread: each window's loop runs on
/// its own UI thread.
///
/// # Responsibilities
///
/// - Create windows and start their UI threads
/// - Route events to window tasks via channels (fire-and-forget)
/// - Handle app-level commands (exit, create window)
///
/// # What It Does NOT Do
///
/// - Rendering (done by WindowTask)
/// - Layout (done by WindowTask)
/// - Component tree management (done by WindowTask)
pub struct AppHandler {
    /// Shared GPU context for creating window surfaces.
    graphics: GraphicsContext,

    /// Registry of open windows and their event channels.
    windows: WindowManager,

    /// Registered app window scenes by kind.
    window_scenes: FxHashMap<crate::window::WindowKind, WindowSceneDefinition>,

    /// App-facing session lifecycle store.
    session_store: SharedWindowSessionStore,

    /// Controller installed into each window environment and session context.
    window_controller: WindowController,

    /// Control plane channels for app-level communication.
    channels: ControlChannelsTx,

    /// KUI runtime context: mounted view work spawns on it, and each
    /// window's UI thread enters its handle.
    runtime_context: RuntimeContext,

    /// Every window's UI thread, and each closed window's `Arc<Window>`
    /// until its thread ended. App exit joins them before the handler drops
    /// (D4).
    ui_threads: UiThreads,

    /// Window sessions waiting to be created on next `resumed` event.
    pending_windows: Vec<PendingWindowOpen>,

    /// Whether initial windows have been created.
    initialized: bool,

    /// Current state of modifier keys (Shift, Ctrl, Alt, Super).
    current_modifiers: Modifiers,

    /// Last cursor position per window (for mouse button events).
    cursor_positions: rustc_hash::FxHashMap<WindowId, (f32, f32)>,

    /// Per-window phase classifier for winit's shared wheel callback.
    /// Besides the direct finger transaction it recognizes macOS's adjacent
    /// momentum transaction, whose `momentumPhase` is exposed by winit as a
    /// second Started/Moved/Ended sequence. See [`MouseWheelSequence`].
    mouse_wheel_sequences: rustc_hash::FxHashMap<WindowId, MouseWheelSequence>,

    /// Stamps input with the OS event time.
    event_clock: EventClock,

    /// App-level environment installers applied to every new window's root
    /// environment. Shared via `Arc` so this handler can hand windows the
    /// same instances without cloning the underlying data.
    env_entries: Arc<Vec<EnvEntry>>,

    /// Optional clipboard backend override installed on every new window's
    /// container. `None` keeps the container's default (`MemoryClipboardService`).
    clipboard_override: Option<Arc<dyn crate::app::ClipboardService>>,

    /// Optional app observer for durable window-session persistence.
    session_observer: Option<WindowSessionChangeHandler>,

    /// The OS activity flags this host last read (V1-D17). Every window's
    /// loop reads them at the top of each iteration (DLH-i).
    os_activity: Arc<OsActivityCell>,

    /// `App::run`'s one event-loop proxy. Each winit proxy, clones
    /// included, adds a run-loop source that is never removed, so the
    /// handler shares that proxy's `Arc` and never clones the proxy. A
    /// window's death notice wakes the host through it.
    proxy: Arc<EventLoopProxy<HostWake>>,

    /// Background changes a full window queue refused: the layer has the
    /// colour already, so each is sent again on the next turn until the
    /// window's UI thread takes it. Empty unless a UI thread stalled.
    unsent_backgrounds: Vec<(WindowId, Color)>,
}

struct PendingWindowOpen {
    request: WindowOpenRequest,
    response: Option<OpenWindowResponse>,
}

pub(super) struct AppHandlerConfig {
    pub(super) graphics: GraphicsContext,
    pub(super) channels: ControlChannelsTx,
    pub(super) runtime_context: RuntimeContext,
    pub(super) window_scenes: FxHashMap<crate::window::WindowKind, WindowSceneDefinition>,
    pub(super) initial_windows: Vec<WindowOpenRequest>,
    pub(super) session_store: SharedWindowSessionStore,
    pub(super) window_controller: WindowController,
    pub(super) env_entries: Arc<Vec<EnvEntry>>,
    pub(super) session_observer: Option<WindowSessionChangeHandler>,
    pub(super) clipboard_override: Option<Arc<dyn crate::app::ClipboardService>>,
    pub(super) os_activity: Arc<OsActivityCell>,
    pub(super) proxy: Arc<EventLoopProxy<HostWake>>,
}

#[derive(Clone)]
struct ResolvedPlacement {
    position: Option<WindowPosition>,
    monitor: Option<WindowMonitorIdentity>,
    monitor_handle: Option<MonitorHandle>,
}

/// Inputs `AppHandler::build_view_container` needs to construct the
/// per-window [`ViewContainer`] and its session context. Bundled to
/// keep the helper under the clippy `too_many_arguments` cap.
struct ViewContainerInputs<'a> {
    definition: &'a WindowSceneDefinition,
    kind: &'a crate::window::WindowKind,
    session_id: WindowSessionId,
    payload: Option<serde_json::Value>,
    restored: bool,
    wake: Arc<WakeSlot>,
}

/// Fires when assistive technology connects to the window (audit G7).
///
/// Latches the per-window activation flag the container's accessibility
/// gate reads, then pokes a redraw so the next produced frame emits one
/// full `TreeUpdate`. Returning `None` leaves the platform adapter in
/// placeholder state; kui only ever emits full trees, so that first
/// post-activation `update_if_active` is exactly the full update the
/// deferred-activation contract requires. May be called on any thread —
/// both the atomic store and `Window::request_redraw` are thread-safe.
struct AccessibilityActivationHandler {
    active: Arc<std::sync::atomic::AtomicBool>,
    window: Arc<Window>,
}

impl ActivationHandler for AccessibilityActivationHandler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.active
            .store(true, std::sync::atomic::Ordering::Release);
        // Wake the producer: the redraw arrives as an input-class wake, so
        // the clean-frame gate cannot skip the frame that pushes the
        // initial tree.
        self.window.request_redraw();
        None
    }
}

struct AccessibilityActionHandler {
    event_tx: crate::event::WindowEventTx,
}

impl ActionHandler for AccessibilityActionHandler {
    fn do_action(&mut self, request: ActionRequest) {
        let _ = self
            .event_tx
            .send(WindowEvent::AccessibilityAction(request));
    }
}

/// Fires when assistive technology disconnects, un-latching the
/// activation flag so the producer stops building tree updates. The
/// macOS adapter never delivers this (its `SubclassingAdapter` ignores
/// the deactivation handler); there a once-activated window keeps
/// building updates — exactly the pre-G7 behavior — while Windows/Unix
/// adapters do deactivate and reclaim the win.
struct AccessibilityDeactivationHandler {
    active: Arc<std::sync::atomic::AtomicBool>,
}

impl DeactivationHandler for AccessibilityDeactivationHandler {
    fn deactivate_accessibility(&mut self) {
        self.active
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

impl AppHandler {
    /// Creates a new event handler.
    ///
    /// # Arguments
    ///
    /// * `graphics` - The shared GPU context
    /// * `channels` - Control plane channels for the async runtime
    /// * `runtime_context` - Runtime context for spawning tasks
    /// * `initial_windows` - Windows to create on startup
    pub fn new(config: AppHandlerConfig) -> Self {
        let AppHandlerConfig {
            graphics,
            channels,
            runtime_context,
            window_scenes,
            initial_windows,
            session_store,
            window_controller,
            env_entries,
            session_observer,
            clipboard_override,
            os_activity,
            proxy,
        } = config;
        Self {
            graphics,
            windows: WindowManager::new(),
            window_scenes,
            session_store,
            window_controller,
            channels,
            runtime_context,
            ui_threads: UiThreads::default(),
            pending_windows: initial_windows
                .into_iter()
                .map(|request| PendingWindowOpen {
                    request,
                    response: None,
                })
                .collect(),
            initialized: false,
            current_modifiers: Modifiers::empty(),
            cursor_positions: rustc_hash::FxHashMap::default(),
            mouse_wheel_sequences: rustc_hash::FxHashMap::default(),
            event_clock: EventClock::new(),
            env_entries,
            clipboard_override,
            session_observer,
            os_activity,
            proxy,
            unsent_backgrounds: Vec::new(),
        }
    }

    /// Creates a window and starts its UI thread.
    ///
    /// This method:
    /// 1. Creates a winit window
    /// 2. Creates a GPU surface (must be on main thread for macOS)
    /// 3. Creates event channel
    /// 4. Runs the WindowTask on the window's UI thread (transfers surface ownership)
    /// 5. Registers minimal window entry for event routing
    fn create_window(&mut self, event_loop: &ActiveEventLoop, pending: PendingWindowOpen) {
        let PendingWindowOpen { request, response } = pending;
        let kind = request.kind().clone();
        let Some(definition) = self.window_scenes.get(&kind).cloned() else {
            respond_open(response, Err(WindowError::UnknownKind(kind)));
            return;
        };

        if let Some(handle) = self.try_reactivate_singleton(&kind, &definition, request.options()) {
            respond_open(response, Ok(handle));
            return;
        }

        let (kind, mut options, payload, requested_session_id, restored) = request.into_parts();
        let resolved_placement = Self::resolve_placement(event_loop, &options);
        options.position = resolved_placement.position;
        options.monitor = resolved_placement.monitor.clone();
        let session_id = requested_session_id.unwrap_or_else(WindowSessionId::next);
        self.session_store.write().insert_opening(
            session_id,
            kind.clone(),
            definition.policy,
            options.clone(),
            payload.clone(),
        );

        let attrs = Self::build_window_attributes(&options, &resolved_placement);
        let window = Self::create_native_window(event_loop, attrs, &options, &resolved_placement);
        let id = WindowId::next();

        // The window's one wake transport (KUI v2): the scheduler binding,
        // the render thread, the link thread and the window's event channel
        // all signal it.
        let wake = WakeSlot::new();
        let (event_tx, event_rx) = create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        // `self.proxy.clone()` clones the `Arc`, not the proxy: each winit
        // proxy adds a run-loop source that is never removed.
        let host_calls = Arc::new(HostCallCell::new(id, self.proxy.clone()));
        #[cfg(feature = "testing")]
        crate::window::injector::register(session_id, event_tx.clone(), window.clone());
        // Per-window AT-activation latch (audit G7): starts inactive; the
        // activation handler flips it on AT connect, the container's
        // accessibility gate reads it each frame, and `update_if_active`
        // below it never sees a discarded eager build again.
        let a11y_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let accessibility_adapter = AccessKitWinitAdapter::with_direct_handlers(
            event_loop,
            window.as_ref(),
            AccessibilityActivationHandler {
                active: Arc::clone(&a11y_active),
                window: window.clone(),
            },
            AccessibilityActionHandler {
                event_tx: event_tx.clone(),
            },
            AccessibilityDeactivationHandler {
                active: Arc::clone(&a11y_active),
            },
        );

        // The window stays hidden until its first frame is being built: the
        // surface and the layer's background come first, so the window is
        // never shown without them.
        let surface = WindowSurface::new(
            &self.graphics,
            window.clone(),
            options.latency_profile,
            options.background,
        );
        self.windows.insert(
            id,
            window.clone(),
            event_tx,
            Arc::clone(&host_calls),
            accessibility_adapter,
        );
        // S-06: the display's native period seeds the window's period
        // below.
        self.read_display(id);

        let (period, vsync) = window_vsync(&mut self.windows, id, &window, &wake);
        let (mut container, size) = self.build_view_container(
            ViewContainerInputs {
                definition: &definition,
                kind: &kind,
                session_id,
                payload,
                restored,
                wake: Arc::clone(&wake),
            },
            &mut options,
            event_loop,
        );
        container.set_accessibility_activation(a11y_active);

        let mut task = WindowTask::new(WindowTaskConfig {
            id,
            session_id,
            host_calls,
            surface,
            container,
            event_rx,
            wake,
            vsync,
            clock: Arc::new(kui_frame::SystemClock),
            period,
            command_tx: self.channels.command_tx.clone(),
            size,
            default_font_family: self.graphics.default_font_family.clone(),
            latency_profile: options.latency_profile,
            os_activity: Arc::clone(&self.os_activity),
            // Share the live pipeline set, queue and text system (cloned
            // `Arc`s) so the window task can build a UI-thread offscreen
            // renderer for devtools screenshots without touching the render
            // thread.
            #[cfg(feature = "devtools")]
            screenshot_gpu: Some(crate::devtools::ScreenshotGpu {
                pipelines: Arc::clone(&self.graphics.pipelines),
                queue: Arc::clone(&self.graphics.queue),
                text_system: Arc::clone(&self.graphics.text_system),
                gpu_errors: self.graphics.gpu_errors.clone(),
            }),
        });
        task.set_scale_factor(window.scale_factor());

        self.record_window_open(session_id, id, window.as_ref());
        self.maybe_start_devtools(&mut task);
        let built_at = WindowGeometry::new(size, window.scale_factor());
        self.start_and_show(task, id, window.as_ref(), options.focus_on_open, built_at);

        let _ = self
            .channels
            .control_tx
            .send(AppControlEvent::WindowCreated { session_id });
        respond_open(
            response,
            Ok(WindowHandle::new(
                session_id,
                kind,
                self.window_controller.clone(),
            )),
        );
    }

    /// If `kind` is a [`Singleton`](WindowInstancePolicy::Singleton)
    /// already represented in the session store, focus the existing
    /// session (when the new request asked for focus-on-open) and
    /// return a handle to it. Otherwise return `None` so the caller
    /// proceeds with a fresh window creation.
    fn try_reactivate_singleton(
        &mut self,
        kind: &crate::window::WindowKind,
        definition: &WindowSceneDefinition,
        request_options: &crate::window::WindowOptions,
    ) -> Option<WindowHandle> {
        if definition.policy != WindowInstancePolicy::Singleton {
            return None;
        }
        let existing = self.session_store.read().open_singleton(kind)?;
        if request_options.focus_on_open {
            let _ = self.focus_session(existing.id);
        }
        Some(WindowHandle::new(
            existing.id,
            existing.kind,
            self.window_controller.clone(),
        ))
    }

    /// Assemble the winit [`WindowAttributes`] from user-facing
    /// [`WindowOptions`] plus the already-resolved monitor placement.
    fn build_window_attributes(
        options: &crate::window::WindowOptions,
        placement: &ResolvedPlacement,
    ) -> WindowAttributes {
        let preferred_theme =
            options
                .theme_controller
                .as_ref()
                .and_then(|controller| match controller.mode() {
                    ThemeMode::System => None,
                    ThemeMode::Light => Some(winit::window::Theme::Light),
                    ThemeMode::Dark => Some(winit::window::Theme::Dark),
                });
        let mut attrs = WindowAttributes::default()
            .with_title(&options.title)
            .with_inner_size(winit::dpi::LogicalSize::new(options.width, options.height))
            .with_resizable(options.resizable)
            .with_theme(preferred_theme)
            .with_visible(false);
        if let Some((min_w, min_h)) = options.min_size {
            attrs = attrs.with_min_inner_size(winit::dpi::LogicalSize::new(min_w, min_h));
        }
        if let Some(position) = options.position {
            attrs = attrs.with_position(winit::dpi::Position::Logical(
                winit::dpi::LogicalPosition::new(f64::from(position.x), f64::from(position.y)),
            ));
        }
        match options.presentation {
            WindowPresentation::Windowed => {}
            WindowPresentation::Maximized => {
                attrs = attrs.with_maximized(true);
            }
            WindowPresentation::Fullscreen => {
                attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(
                    placement.monitor_handle.clone(),
                )));
            }
        }
        attrs
    }

    /// Create the native winit window, force its position to the
    /// caller-requested logical coordinate (a workaround for
    /// platforms where `WindowAttributes::with_position` is hint-only),
    /// and apply the requested presentation (windowed/maximized/
    /// fullscreen).
    fn create_native_window(
        event_loop: &ActiveEventLoop,
        attrs: WindowAttributes,
        options: &crate::window::WindowOptions,
        placement: &ResolvedPlacement,
    ) -> Arc<Window> {
        let window = event_loop
            .create_window(attrs)
            .expect("Failed to create window");
        let window = Arc::new(window);
        crate::metrics::startup::StartupTimeline::global()
            .stamp(crate::metrics::startup::StartupStage::WindowCreated);
        if let Some(position) = options.position {
            window.set_outer_position(winit::dpi::Position::Logical(
                winit::dpi::LogicalPosition::new(f64::from(position.x), f64::from(position.y)),
            ));
        }
        Self::apply_presentation(
            window.as_ref(),
            options.presentation,
            placement.monitor_handle.clone(),
        );
        window
    }

    /// Build the per-window [`ViewContainer`], seeding it with the
    /// shared env entries, the requested theme controller and the
    /// initial size. Returns the container plus the
    /// initial size for downstream [`WindowTaskConfig`] wiring.
    fn build_view_container(
        &mut self,
        inputs: ViewContainerInputs<'_>,
        options: &mut crate::window::WindowOptions,
        event_loop: &ActiveEventLoop,
    ) -> (ViewContainer, Size) {
        let session_context = crate::window::WindowSessionContext::new(
            inputs.session_id,
            inputs.kind.clone(),
            inputs.payload,
            self.window_controller.clone(),
            inputs.restored,
        );
        let view_factory = inputs.definition.view_factory(session_context);
        let mut container = ViewContainer::with_runtime_context(
            view_factory,
            self.runtime_context.clone(),
            inputs.wake,
        );

        if let Some(clipboard) = self.clipboard_override.clone() {
            container.set_clipboard(clipboard);
        }

        for entry in self.env_entries.iter() {
            container
                .environment_mut()
                .insert_dyn(entry.type_id, entry.value.clone());
        }

        if let Some(controller) = options.theme_controller.take() {
            let system_scheme = event_loop
                .system_theme()
                .map(system_scheme_from_winit)
                .unwrap_or_default();
            controller.set_system_color_scheme(system_scheme);
            container.set_theme_controller(controller);
        }

        let size = Size::new(options.width as f32, options.height as f32);
        container.resize(size);

        (container, size)
    }

    /// Mark the session as fully open in the session store, seed its
    /// monitor + presentation snapshots from the live window, and fan
    /// out to the optional session observer.
    fn record_window_open(&mut self, session_id: WindowSessionId, id: WindowId, window: &Window) {
        {
            let mut store = self.session_store.write();
            store.mark_open(session_id, id);
            store.update_monitor(
                session_id,
                window
                    .current_monitor()
                    .map(|monitor| Self::monitor_identity(&monitor)),
            );
            store.update_presentation(session_id, Self::presentation_for_window(window));
        }
        self.notify_session_observer();
    }

    /// Hand the window's first-present release (and, with metrics, its
    /// timings) to its entry, start its task and show it.
    ///
    /// The UI thread builds the first frame at once (the scheduler starts
    /// with geometry pending, so no redraw request is needed); the window is
    /// shown while it does. Its render thread takes the drawable only when
    /// the system reports the window visible (`handle_occluded`).
    fn start_and_show(
        &mut self,
        task: WindowTask,
        id: WindowId,
        window: &Window,
        focus: bool,
        built_at: WindowGeometry,
    ) {
        if let Some(entry) = self.windows.get_mut(id) {
            entry.first_present = FirstPresentHold::new(task.first_present_release(), built_at);
            #[cfg(feature = "metrics")]
            {
                entry.timings = Some(task.timings());
            }
        }
        #[cfg(feature = "metrics")]
        let timings = task.timings();
        self.spawn_window_task(task, id);
        Self::show_window(
            window,
            focus,
            #[cfg(feature = "metrics")]
            &timings,
        );
    }

    /// Run the window's frame loop on a UI thread of its own (MOD-01):
    /// `kui-ui-<id>`, at user-interactive QoS, inside the app's runtime.
    fn spawn_window_task(&mut self, task: WindowTask, id: WindowId) {
        let handle = UiThread {
            name: format!("kui-ui-{id:?}"),
            runtime: self.runtime_context.handle().clone(),
            on_exit: Some(window_exit_notice(self.channels.command_tx.clone())),
            // H07 cut 1: an unwind on the UI thread closes the window. After
            // the event loop ended the send fails; app exit drops the window
            // itself.
            on_death: Some(Box::new({
                let proxy = Arc::clone(&self.proxy);
                move || {
                    let _ = proxy.send_event(HostWake::UiThreadDied(id));
                }
            })),
        }
        .spawn(task)
        .expect("spawn the window's UI thread");
        self.ui_threads.insert(id, handle);
    }

    /// Remove window `id` and release its UI thread without waiting. The
    /// window is hidden at once. Dropping the entry drops its event
    /// sender, which disconnects the channel and ends the loop; the host
    /// keeps the window's `Arc<Window>` until the UI thread ended, so the
    /// `NSWindow` closes on the main thread, in `UiThreads::prune` on the
    /// turn the ended thread wakes or in `shutdown_ui_threads` at exit (D4).
    fn release_window(&mut self, id: WindowId) {
        if let Some(entry) = self.windows.remove(id) {
            entry.window.set_visible(false);
            self.ui_threads.release(id, entry.window);
        }
    }

    /// App exit: signal every window's loop `SHUTDOWN` and join its UI
    /// thread, open windows' and closing ones', within
    /// [`UI_THREAD_EXIT_TIMEOUT`] in all (D4). `App::run` calls it after
    /// the event loop returned and before the handler drops.
    pub(super) fn shutdown_ui_threads(&mut self) {
        let detached = self.ui_threads.shutdown_all(UI_THREAD_EXIT_TIMEOUT);
        if detached > 0 {
            tracing::warn!(
                detached,
                "window UI threads still running at exit were detached"
            );
        }
    }

    fn modifiers_after_key_event(
        mut modifiers: Modifiers,
        key: &Key,
        state: winit::event::ElementState,
    ) -> Modifiers {
        let pressed = state == winit::event::ElementState::Pressed;
        match key {
            Key::Named(NamedKey::Shift) => modifiers.shift = pressed,
            Key::Named(NamedKey::Control) => modifiers.control = pressed,
            Key::Named(NamedKey::Alt) => modifiers.alt = pressed,
            Key::Named(NamedKey::Super) => modifiers.super_key = pressed,
            Key::Character(_) | Key::Named(_) | Key::Unidentified => {}
        }
        modifiers
    }

    fn window_pointer_entered_event(timestamp: EventTimestamp) -> InputEvent {
        InputEvent::WindowPointerEntered { timestamp }
    }

    fn resolve_placement(
        event_loop: &ActiveEventLoop,
        options: &crate::window::WindowOptions,
    ) -> ResolvedPlacement {
        let monitors: Vec<_> = event_loop
            .available_monitors()
            .map(|monitor| {
                let identity = Self::monitor_identity(&monitor);
                (monitor, identity)
            })
            .collect();
        let selected_index = options
            .display
            .and_then(|id| Self::display_monitor_index(id, &monitors))
            .or_else(|| Self::best_monitor_index(options.monitor.as_ref(), &monitors))
            .or_else(|| Self::primary_monitor_index(event_loop, &monitors))
            .or_else(|| (!monitors.is_empty()).then_some(0));
        let (monitor_handle, monitor_identity) = selected_index
            .and_then(|index| monitors.get(index).cloned())
            .map_or((None, None), |(handle, identity)| {
                (Some(handle), Some(identity))
            });

        let placement = options.current_placement();
        let resolved = if let Some(monitor) = &monitor_identity {
            placement.clamped_to_monitor(monitor)
        } else {
            placement
        };

        ResolvedPlacement {
            position: resolved.position,
            monitor: resolved.monitor.or(monitor_identity),
            monitor_handle,
        }
    }

    /// The monitor whose system display id is `id` (`WindowOptions::display`).
    /// An id no active monitor has is logged and falls through to the saved
    /// monitor, then the primary one. Only macOS names displays by id here.
    fn display_monitor_index(
        id: u32,
        monitors: &[(MonitorHandle, WindowMonitorIdentity)],
    ) -> Option<usize> {
        #[cfg(target_os = "macos")]
        let found = {
            use winit::platform::macos::MonitorHandleExtMacOS;

            display_index(monitors.iter().map(|(monitor, _)| monitor.native_id()), id)
        };
        #[cfg(not(target_os = "macos"))]
        let found = {
            let _ = monitors;
            None
        };
        if found.is_none() {
            tracing::warn!(
                display = id,
                "no active display has this id; using the default"
            );
        }
        found
    }

    fn best_monitor_index(
        saved: Option<&WindowMonitorIdentity>,
        monitors: &[(MonitorHandle, WindowMonitorIdentity)],
    ) -> Option<usize> {
        let saved = saved?;
        monitors
            .iter()
            .enumerate()
            .map(|(index, (_, identity))| (index, identity.match_score(saved)))
            .filter(|(_, score)| *score > 0)
            .max_by_key(|(_, score)| *score)
            .map(|(index, _)| index)
    }

    fn primary_monitor_index(
        event_loop: &ActiveEventLoop,
        monitors: &[(MonitorHandle, WindowMonitorIdentity)],
    ) -> Option<usize> {
        let primary = event_loop.primary_monitor()?;
        let primary_identity = Self::monitor_identity(&primary);
        monitors
            .iter()
            .position(|(_, identity)| identity.match_score(&primary_identity) >= 3)
    }

    fn monitor_identity(monitor: &MonitorHandle) -> WindowMonitorIdentity {
        let position = monitor.position();
        let size = monitor.size();
        WindowMonitorIdentity::new(
            monitor.name(),
            WindowPhysicalPosition::new(position.x, position.y),
            WindowPhysicalSize::new(size.width, size.height),
            monitor.scale_factor(),
        )
    }

    fn apply_presentation(
        window: &Window,
        presentation: WindowPresentation,
        monitor: Option<MonitorHandle>,
    ) {
        match presentation {
            WindowPresentation::Windowed => {
                window.set_fullscreen(None);
                window.set_maximized(false);
            }
            WindowPresentation::Maximized => {
                window.set_fullscreen(None);
                window.set_maximized(true);
            }
            WindowPresentation::Fullscreen => {
                window.set_fullscreen(Some(Fullscreen::Borderless(monitor)));
            }
        }
    }

    fn presentation_for_window(window: &Window) -> WindowPresentation {
        if window.fullscreen().is_some() {
            WindowPresentation::Fullscreen
        } else if window.is_maximized() {
            WindowPresentation::Maximized
        } else {
            WindowPresentation::Windowed
        }
    }

    fn focus_window_with_attention(window: &Window) {
        window.focus_window();
        if !window.has_focus() {
            window.request_user_attention(Some(UserAttentionType::Informational));
        }
    }

    fn update_session_window_state(&mut self, session_id: WindowSessionId, window: &Window) {
        {
            let mut store = self.session_store.write();
            store.update_monitor(
                session_id,
                window
                    .current_monitor()
                    .map(|monitor| Self::monitor_identity(&monitor)),
            );
            store.update_presentation(session_id, Self::presentation_for_window(window));
        }
        self.notify_session_observer();
    }

    fn notify_session_observer(&self) {
        if let Some(observer) = &self.session_observer {
            Self::notify_observer_with_snapshot(&self.session_store, observer);
        }
    }

    /// Snapshot the session store and hand the snapshot to `observer`,
    /// with the store lock released before the observer runs.
    ///
    /// The snapshot is bound first deliberately: written as
    /// `observer(store.read().snapshot())`, the read guard is a temporary
    /// inside the call expression and survives ACROSS the observer — which
    /// persists sessions to disk, on the winit thread, for every
    /// Moved/Resized/Focus notification. Holding the lock there blocks
    /// tokio-side readers; with a queued writer, parking_lot's
    /// non-recursive read lock turns a re-entrant read inside the observer
    /// into a self-deadlock. Binding drops the guard at the semicolon.
    fn notify_observer_with_snapshot(
        store: &SharedWindowSessionStore,
        observer: &WindowSessionChangeHandler,
    ) {
        let snapshot = store.read().snapshot();
        observer(snapshot);
    }

    /// Start the devtools socket server (once per process) and open
    /// `task`'s request channel, whose sends wake the window's loop
    /// (`DEVTOOLS`).
    ///
    /// Guarded by `KUI_DEVTOOLS`; a process-wide latch ensures only the
    /// first window binds the socket — subsequent windows skip wiring so
    /// the socket is never stolen.
    #[cfg(feature = "devtools")]
    fn maybe_start_devtools(&self, task: &mut WindowTask) {
        if std::env::var_os("KUI_DEVTOOLS").is_some() {
            use std::sync::atomic::{AtomicBool, Ordering};
            // Bind the socket for the FIRST devtools window only. A second
            // window must not rebind (and steal) the socket, so flip the latch
            // with a compare-exchange and skip wiring on later windows.
            static SERVED: AtomicBool = AtomicBool::new(false);
            if SERVED
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                let dtx = task.open_devtools();
                let sock = std::env::var_os("KUI_DEVTOOLS_SOCK").map(std::path::PathBuf::from);
                // `serve()` calls `tokio::spawn`; this runs on the winit thread
                // outside any runtime, so enter the app runtime's handle first.
                let _enter = self.runtime_context.handle().enter();
                match crate::devtools::serve(dtx, sock) {
                    Ok(path) => {
                        tracing::info!(socket = %path.display(), "devtools channel listening")
                    }
                    Err(e) => tracing::warn!(error = %e, "devtools serve failed"),
                }
            }
        }
    }

    #[cfg(not(feature = "devtools"))]
    #[allow(clippy::unused_self)]
    fn maybe_start_devtools(&self, _task: &mut WindowTask) {}
}

/// The animation-frame interval for `window`: the native period of the
/// display it was last read on (S-06), else its monitor's refresh rate as
/// winit reports it.
///
/// NSScreen's `minimumRefreshInterval` keeps a fractional rate exact, while
/// winit's CVDisplayLink fallback truncates to whole Hz (59.94 Hz reads as
/// 59 Hz). Off macOS the cached display's maximum is the highest video
/// mode, not the current one, so winit's current rate stays first there.
/// Returns `None` if nothing reports a rate (e.g. off-screen during a
/// drag); callers keep the previously-seeded interval then.
fn animation_frame_interval_for_window(
    window: &Window,
    display: &RefCell<Option<DisplayInfo>>,
) -> Option<std::time::Duration> {
    let screen = if cfg!(target_os = "macos") {
        display
            .borrow()
            .as_ref()
            .and_then(DisplayInfo::native_period)
    } else {
        None
    };
    preferred_frame_interval(screen, || {
        window
            .current_monitor()
            .and_then(|monitor| monitor.refresh_rate_millihertz())
    })
}

/// The screen's period when known, else winit's millihertz reading, read
/// only when needed.
fn preferred_frame_interval(
    screen: Option<std::time::Duration>,
    winit_millihertz: impl FnOnce() -> Option<u32>,
) -> Option<std::time::Duration> {
    screen.or_else(|| winit_millihertz().and_then(frame_interval_from_millihertz))
}

/// Forward `interval` through `send` unless it is the one last delivered.
///
/// `Moved` fires for every step of a drag, and each `FrameIntervalChanged`
/// costs the window task a scheduler period change and a wake of the link
/// thread. Where the display link's period differs from the mode's
/// whole-millihertz rate, a repeat would also overwrite the link's exact
/// period until its next tick. A refused send (a full queue) is not
/// recorded, so the next event tries again.
fn forward_frame_interval(
    last: &Cell<Option<Duration>>,
    interval: Duration,
    send: impl FnOnce(Duration) -> bool,
) {
    if last.get() != Some(interval) && send(interval) {
        last.set(Some(interval));
    }
}

/// Tell the window task its display's frame interval, if it changed.
fn send_frame_interval_if_changed(entry: &WindowEntry) {
    if let Some(interval) =
        animation_frame_interval_for_window(entry.window.as_ref(), &entry.last_display_info)
    {
        forward_frame_interval(&entry.last_frame_interval, interval, |interval| {
            entry
                .event_tx
                .send(WindowEvent::FrameIntervalChanged { interval })
                .is_ok()
        });
    }
}

/// One refresh period for a new window (its frame scheduler owns it from
/// here) and its V1 vsync source (V1-D05), ticking into `wake`.
///
/// The source is the NSView display link, then CVDisplayLink, then the
/// deadline grid. It is built here, on the main thread, from the visible
/// window's borrowed `WindowHandle`. A CV source comes with a display
/// follower, which the window's entry keeps so that `window_event` moves
/// its registration when the window changes display. The entry must
/// already be in `windows`. The period is the display's native period,
/// read into the entry by `AppHandler::read_display` just before (S-06).
fn window_vsync(
    windows: &mut WindowManager,
    id: WindowId,
    window: &Window,
    wake: &Arc<WakeSlot>,
) -> (std::time::Duration, Box<dyn kui_frame::VsyncSource>) {
    let period = windows
        .get(id)
        .and_then(|entry| animation_frame_interval_for_window(window, &entry.last_display_info))
        .unwrap_or(kui_frame::vsync::DEFAULT_PERIOD);
    let sink: Arc<dyn kui_frame::LinkSink> = Arc::clone(wake) as Arc<dyn kui_frame::LinkSink>;
    let super::vsync_select::WindowVsync {
        source: vsync,
        follower,
    } = super::vsync_select::window_vsync_source(window, period, sink);
    if let Some(entry) = windows.get_mut(id) {
        entry.vsync_follower = follower;
        entry.last_frame_interval.set(Some(period));
        entry.wake = Some(Arc::clone(wake));
        note_display_changed(entry);
    }
    (period, vsync)
}

/// Re-read the window's display into `last`, and log a `kui::display` line
/// when a field changed. `Moved` fires for every step of a drag, so an
/// unchanged display logs nothing. The period seed reads the cache
/// (S-06). Returns whether the display changed.
fn log_display_change_if_new(window: &Window, last: &RefCell<Option<DisplayInfo>>) -> bool {
    if let Some(info) = DisplayInfo::for_window(window)
        && cache_display_info(last, info)
        && let Some(info) = last.borrow().as_ref()
    {
        tracing::debug!(target: "kui::display", %info, "the window's display changed");
        return true;
    }
    false
}

/// Tell the window's render thread that its display changed, and to which:
/// the display depth and the learned reserve (L5) it reads belong to one
/// display.
fn note_display_changed(entry: &WindowEntry) {
    if let Some(wake) = &entry.wake {
        let display = super::vsync_select::current_display(&entry.window);
        wake.note_display_changed(display.unwrap_or(0));
    }
}

/// Send a background change to the window's UI thread. `true` when its
/// queue was full: the caller keeps the colour and sends it again. A newer
/// colour replaces a queued one, so a queue full of them never refuses.
fn send_background(entry: &WindowEntry, color: Color) -> bool {
    matches!(
        entry.event_tx.send(WindowEvent::Background { color }),
        Err(tokio::sync::mpsc::error::TrySendError::Full(_))
    )
}

/// Convert a monitor refresh rate (in milliHertz, the unit winit returns)
/// to a per-frame `Duration`. Returns `None` for zero — the only
/// arithmetically dangerous value and also the marker winit uses to
/// indicate "no rate reported".
fn frame_interval_from_millihertz(millihz: u32) -> Option<std::time::Duration> {
    if millihz == 0 {
        None
    } else {
        Some(std::time::Duration::from_secs_f64(
            1000.0 / f64::from(millihz),
        ))
    }
}

impl ApplicationHandler<HostWake> for AppHandler {
    /// Called when the application is resumed (or first started).
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.initialized {
            // Create all pending initial windows
            let pending = std::mem::take(&mut self.pending_windows);
            for pending_window in pending {
                self.create_window(event_loop, pending_window);
            }
            self.initialized = true;
        }
    }

    /// The start of a run-loop turn, before winit handles the event that
    /// woke the loop: every window's pending host calls are made now, so
    /// they are applied before any event of a later turn is handled. The
    /// wakes for them, delivered at this turn's end, find the cells empty.
    ///
    /// Not covered: a key that arrives in the same turn as the click's wake
    /// can still reach the system before IME is on, so with a Japanese or
    /// Chinese input method the first key after a click may be typed as a
    /// raw letter.
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, _cause: StartCause) {
        self.drain_host_calls();
    }

    /// A proxy wake: re-arm the latch, then drain (lost-wake safe, H01).
    /// A window's death notice closes that window; the turn's
    /// `about_to_wait` then drops it, since its thread has ended.
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HostWake) {
        match event {
            HostWake::Commands => {
                self.channels.command_rx.begin_drain();
                self.drain_commands(event_loop);
            }
            HostWake::OsActivity => self.broadcast_os_activity(),
            HostWake::UiThreadDied(id) => self.fail_close(event_loop, id),
            HostWake::HostCalls(id) => self.apply_host_calls(id),
        }
    }

    /// Handles window-specific events from the OS.
    ///
    /// All events are forwarded to the window's loop via its channel.
    /// The main thread never blocks on rendering.
    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        winit_id: winit::window::WindowId,
        event: WinitWindowEvent,
    ) {
        // Look up our window ID from winit's ID
        let Some(id) = self.windows.get_by_winit_id(winit_id) else {
            return; // Unknown window, ignore
        };
        let Some(session_id) = self.session_store.read().session_id_for_window(id) else {
            return;
        };

        if let Some(entry) = self.windows.get_mut(id) {
            // Calls this window's UI thread has written by now are made
            // before the event is handled, not at the turn's end when their
            // wake is delivered. This does not reach a key that arrives in
            // the same turn as a click's wake: winit decides whether IME
            // takes a key before it reports it, so that key can still meet
            // IME off. One atomic load when the cell is clean.
            make_owed_host_calls([(&*entry.host_calls, entry.window.as_ref())]);
            entry
                .accessibility_adapter
                .process_event(entry.window.as_ref(), &event);
        }

        // A CV-driven window follows its display. winit 0.30 reports a move
        // as `Moved` (`windowDidMove:`, but not for a move that is part of a
        // resize, hence `Resized`), a backing change as
        // `ScaleFactorChanged`, and occlusion as `Occluded`;
        // `windowDidChangeScreen:` reports nothing. `follow` re-reads the
        // window's monitor and moves the registration only on a change.
        if matches!(
            event,
            WinitWindowEvent::Moved(_)
                | WinitWindowEvent::Resized(_)
                | WinitWindowEvent::ScaleFactorChanged { .. }
                | WinitWindowEvent::Occluded(_)
        ) && let Some(entry) = self.windows.get(id)
            && let Some(follower) = &entry.vsync_follower
        {
            follower.follow(entry.window.as_ref());
        }

        match event {
            WinitWindowEvent::CloseRequested => {
                self.handle_close_requested(event_loop, id, session_id);
            }
            WinitWindowEvent::Resized(size) => self.handle_resized(id, session_id, size),
            WinitWindowEvent::ScaleFactorChanged {
                scale_factor,
                inner_size_writer,
            } => self.handle_scale_factor_changed(
                winit_id,
                session_id,
                scale_factor,
                inner_size_writer,
            ),
            WinitWindowEvent::RedrawRequested => self.handle_redraw_requested(id),
            WinitWindowEvent::Occluded(occluded) => self.handle_occluded(id, occluded),
            WinitWindowEvent::ThemeChanged(theme) => self.handle_theme_changed(id, theme),
            WinitWindowEvent::Moved(position) => self.handle_moved(id, session_id, position),
            WinitWindowEvent::CursorMoved { position, .. } => {
                self.handle_cursor_moved(id, position);
            }
            WinitWindowEvent::MouseInput { state, button, .. } => {
                self.handle_mouse_input(id, state, button);
            }
            WinitWindowEvent::MouseWheel { delta, phase, .. } => {
                self.handle_mouse_wheel(id, delta, phase);
            }
            WinitWindowEvent::PinchGesture { delta, phase, .. } => {
                self.handle_pinch_gesture(id, delta, phase);
            }
            WinitWindowEvent::CursorEntered { .. } => self.handle_cursor_entered(id),
            WinitWindowEvent::CursorLeft { .. } => self.handle_cursor_left(id),
            WinitWindowEvent::KeyboardInput {
                event: key_event, ..
            } => self.handle_keyboard_input(id, key_event),
            WinitWindowEvent::Ime(ime) => self.handle_ime(id, ime),
            WinitWindowEvent::ModifiersChanged(modifiers) => {
                self.current_modifiers = modifiers.state().into();
            }
            WinitWindowEvent::Focused(focused) => {
                self.handle_focused(id, session_id, focused);
            }
            WinitWindowEvent::DroppedFile(path) => self.handle_dropped_file(id, path),
            _ => {}
        }
    }

    /// Called when the event loop is about to wait for new events.
    ///
    /// Handles app-level commands from the async runtime.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if !self.unsent_backgrounds.is_empty() {
            let windows = &self.windows;
            self.unsent_backgrounds.retain(|&(id, color)| {
                windows
                    .get(id)
                    .is_some_and(|entry| send_background(entry, color))
            });
        }
        // Drain without re-arming; a pending wake then finds an empty queue.
        self.drain_commands(event_loop);
        // Close the windows whose UI thread has ended since (D4); an ending
        // thread wakes the host for this. The list is empty unless a window
        // closed moments ago.
        self.ui_threads.prune();
    }
}

impl AppHandler {
    /// Handle every queued host command.
    fn drain_commands(&mut self, event_loop: &ActiveEventLoop) {
        while let Some(command) = self.channels.command_rx.try_next() {
            self.handle_command(event_loop, command);
        }
    }

    /// Read the OS activity flags; on a change, wake every window's loop,
    /// which reads them from the shared cell at its next iteration (DLH-i).
    /// No event goes through a window queue, so a full queue cannot lose it.
    /// A window opened later reads the cell on its loop's first iteration.
    ///
    /// Runs once per `HostWake::OsActivity`, on the host thread. Each wake
    /// follows its notification, and the wakes are handled in order, so the
    /// last read is the newest state.
    fn broadcast_os_activity(&self) {
        let read = crate::platform::read_os_activity();
        if os_activity_changed(&self.os_activity, read) {
            self.ui_threads.signal_all(WakeReason::EVENT);
        }
    }

    /// Make every window's owed calls: one atomic load per clean window.
    fn drain_host_calls(&self) {
        make_owed_host_calls(
            self.windows
                .entries()
                .map(|entry| (&*entry.host_calls, entry.window.as_ref())),
        );
    }

    /// Make the calls window `id`'s UI thread wrote since the host last
    /// took them, on this thread. A window that closed meanwhile has no
    /// entry, and its calls go with it.
    fn apply_host_calls(&self, id: WindowId) {
        let Some(entry) = self.windows.get(id) else {
            return;
        };
        make_host_calls(entry.host_calls.take(), entry.window.as_ref(), id);
    }

    /// Read a new window's display into its entry. It runs after the
    /// window's surface is created and before its vsync source is built,
    /// which seeds the period from the cached display (S-06).
    ///
    /// A window that is on no screen yet reads nothing: the cache stays
    /// empty and the period falls back to winit's rate or the default, until
    /// a move, a scale change or a later native-period change reads the
    /// display.
    fn read_display(&self, id: WindowId) {
        let Some(entry) = self.windows.get(id) else {
            return;
        };
        // The window task, and its timings, do not exist yet.
        let _ = log_display_change_if_new(entry.window.as_ref(), &entry.last_display_info);
    }

    fn handle_command(&mut self, event_loop: &ActiveEventLoop, command: AppCommand) {
        match command {
            AppCommand::OpenWindow { request, response } => {
                let pending = PendingWindowOpen {
                    request,
                    response: Some(response),
                };
                if self.initialized {
                    self.create_window(event_loop, pending);
                } else {
                    self.pending_windows.push(pending);
                }
            }

            // Close a specific window
            AppCommand::CloseWindow {
                session_id,
                response,
            } => {
                let result = self.close_session(session_id);
                let should_exit = result.is_ok() && self.windows.is_empty();
                let _ = response.send(result);
                if should_exit {
                    let _ = self.channels.control_tx.send(AppControlEvent::Exiting);
                    event_loop.exit();
                }
            }

            AppCommand::FocusWindow {
                session_id,
                response,
            } => {
                let result = self.focus_session(session_id);
                let _ = response.send(result);
            }

            AppCommand::ReadDisplay {
                session_id,
                response,
            } => {
                let result = self.session_window_id(session_id).map(|id| {
                    self.windows
                        .get(id)
                        .and_then(|entry| WindowDisplay::for_window(entry.window.as_ref()))
                });
                let _ = response.send(result);
            }

            AppCommand::RequestRedraw {
                session_id,
                response,
            } => {
                let result = self.session_window_id(session_id).map(|id| {
                    if let Some(entry) = self.windows.get(id) {
                        entry.window.request_redraw();
                    }
                });
                if let Some(response) = response {
                    let _ = response.send(result);
                }
            }

            AppCommand::SetBackground { session_id, color } => {
                if let Ok(id) = self.session_window_id(session_id)
                    && let Some(entry) = self.windows.get(id)
                {
                    // The layer now, on this thread, which owns the view: it
                    // shows wherever no drawable covers. The clear colour and
                    // the one full repaint go to the window's own threads.
                    #[cfg(target_os = "macos")]
                    crate::graphics::set_window_background(&entry.window, color);
                    self.unsent_backgrounds.retain(|&(unsent, _)| unsent != id);
                    if send_background(entry, color) {
                        self.unsent_backgrounds.push((id, color));
                    }
                }
            }

            AppCommand::AccessibilityUpdate { session_id, update } => {
                if let Ok(id) = self.session_window_id(session_id)
                    && let Some(entry) = self.windows.get_mut(id)
                {
                    entry.accessibility_adapter.update_if_active(|| update);
                }
            }

            AppCommand::UpdateSessionState {
                session_id,
                active_scene_id,
            } => {
                self.session_store
                    .write()
                    .update_active_scene(session_id, active_scene_id);
                self.notify_session_observer();
            }

            AppCommand::NativePeriodChanged {
                session_id,
                native_period,
            } => {
                if let Ok(id) = self.session_window_id(session_id)
                    && let Some(entry) = self.windows.get(id)
                {
                    tracing::debug!(
                        target: "kui::display",
                        ?native_period,
                        "the link's native period changed: re-reading the display"
                    );
                    // A window on no screen keeps its cached display.
                    if let Some(info) = DisplayInfo::for_window(entry.window.as_ref()) {
                        cache_display_info(&entry.last_display_info, info);
                    }
                }
            }
        }
    }

    /// Window close requested (X button, Alt+F4, etc.). Removes and hides
    /// the window and releases its UI thread (`release_window`), and
    /// signals the async runtime. Exits the event loop if this was the last
    /// window.
    fn handle_close_requested(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        session_id: WindowSessionId,
    ) {
        self.release_window(id);
        #[cfg(feature = "testing")]
        crate::window::injector::unregister(session_id);
        self.cursor_positions.remove(&id);
        self.mouse_wheel_sequences.remove(&id);
        self.session_store.write().mark_closed(session_id);
        self.notify_session_observer();

        let _ = self
            .channels
            .control_tx
            .send(AppControlEvent::WindowClosed { session_id });

        if self.windows.is_empty() {
            let _ = self.channels.control_tx.send(AppControlEvent::Exiting);
            event_loop.exit();
        }
    }

    /// H07 cut 1: a window whose UI thread died closes through the normal
    /// close path, so it never sits on screen taking input nobody handles.
    /// No restart (H07 cut 3's recovery decision).
    fn fail_close(&mut self, event_loop: &ActiveEventLoop, id: WindowId) {
        if self.windows.get(id).is_none() {
            // It was closing already: the thread died in its teardown.
            return;
        }
        let Some(session_id) = self.session_store.read().session_id_for_window(id) else {
            return;
        };
        tracing::error!(
            ?id,
            ?session_id,
            "the window's UI thread panicked; closing the window"
        );
        self.handle_close_requested(event_loop, id, session_id);
    }

    fn handle_resized(
        &mut self,
        id: WindowId,
        session_id: WindowSessionId,
        size: PhysicalSize<u32>,
    ) {
        let Some(entry) = self.windows.get(id) else {
            return;
        };
        let scale_factor = entry.window.scale_factor();
        let logical = size.to_logical::<f64>(scale_factor);
        let logical_width = logical.width.round().max(1.0) as u32;
        let logical_height = logical.height.round().max(1.0) as u32;
        let geometry =
            WindowGeometry::from_logical_pixels(logical_width, logical_height, scale_factor);
        {
            let mut store = self.session_store.write();
            store.update_size(
                session_id,
                geometry.logical_width(),
                geometry.logical_height(),
            );
            store.update_monitor(
                session_id,
                entry
                    .window
                    .current_monitor()
                    .map(|monitor| Self::monitor_identity(&monitor)),
            );
            store.update_presentation(
                session_id,
                Self::presentation_for_window(entry.window.as_ref()),
            );
        }
        self.notify_session_observer();
        let _ = entry.event_tx.send(WindowEvent::Resized { geometry });
        // Before the visible report, a new geometry is not shown at the old
        // one (`FirstPresentHold`).
        if let Some(entry) = self.windows.get_mut(id) {
            entry.first_present.note_geometry(geometry);
        }
    }

    fn handle_scale_factor_changed(
        &mut self,
        winit_id: winit::window::WindowId,
        session_id: WindowSessionId,
        scale_factor: f64,
        mut inner_size_writer: winit::event::InnerSizeWriter,
    ) {
        let Some(entry) = self.windows.get_entry_by_winit_id(winit_id) else {
            return;
        };
        let (logical_width, logical_height) = self
            .session_store
            .read()
            .size(session_id)
            .unwrap_or_else(|| {
                let physical_size = entry.window.inner_size();
                let logical = physical_size.to_logical::<f64>(scale_factor);
                (
                    logical.width.round().max(1.0) as u32,
                    logical.height.round().max(1.0) as u32,
                )
            });
        let geometry =
            WindowGeometry::from_logical_pixels(logical_width, logical_height, scale_factor);
        let (physical_width, physical_height) = geometry.physical_size();
        let _ = inner_size_writer
            .request_inner_size(PhysicalSize::new(physical_width, physical_height));
        {
            let mut store = self.session_store.write();
            store.update_size(
                session_id,
                geometry.logical_width(),
                geometry.logical_height(),
            );
            store.update_monitor(
                session_id,
                entry
                    .window
                    .current_monitor()
                    .map(|monitor| Self::monitor_identity(&monitor)),
            );
            store.update_presentation(
                session_id,
                Self::presentation_for_window(entry.window.as_ref()),
            );
        }
        self.notify_session_observer();
        let _ = entry
            .event_tx
            .send(WindowEvent::ScaleFactorChanged { geometry });
        // A scale-factor change almost always implies the window crossed
        // onto another monitor: refresh the display first, since the frame
        // interval reads its native period (S-06).
        if log_display_change_if_new(entry.window.as_ref(), &entry.last_display_info) {
            note_display_changed(entry);
        }
        send_frame_interval_if_changed(entry);
        // Before the visible report, a new scale is not shown at the old one.
        if let Some(id) = self.windows.get_by_winit_id(winit_id)
            && let Some(entry) = self.windows.get_mut(id)
        {
            entry.first_present.note_geometry(geometry);
        }
    }

    fn handle_redraw_requested(&self, id: WindowId) {
        if let Some(entry) = self.windows.get(id) {
            let _ = entry.event_tx.send(WindowEvent::RedrawRequested);
        }
    }

    /// Window visibility changed (covered by another window, off-screen,
    /// minimized). While occluded, the `WindowTask`'s frame scheduler idles
    /// and its link stops, so nothing presents to an invisible surface; the
    /// exposure produces one full-damage frame.
    ///
    /// A visible report first lets a new window's render thread present the
    /// frame its UI thread already built, here on the main thread, so the
    /// present does not wait for the UI thread to take the event. When a
    /// resize or scale change came while that frame was held, the report
    /// leaves the release to the window task, which makes it once the frame
    /// at the new geometry is published.
    fn handle_occluded(&mut self, id: WindowId, occluded: bool) {
        if let Some(entry) = self.windows.get_mut(id) {
            #[cfg(feature = "metrics")]
            if !occluded && let Some(timings) = &entry.timings {
                timings.note_visible(std::time::Instant::now());
            }
            entry.first_present.note_occluded(occluded);
            let _ = entry.event_tx.send(WindowEvent::Occluded { occluded });
        }
    }

    /// Show a new window, focusing it when asked.
    fn show_window(
        window: &Window,
        focus: bool,
        #[cfg(feature = "metrics")] timings: &crate::metrics::WindowTimings,
    ) {
        window.set_visible(true);
        #[cfg(feature = "metrics")]
        timings.note_shown(std::time::Instant::now());
        if focus {
            Self::focus_window_with_attention(window);
        }
    }

    fn handle_theme_changed(&self, id: WindowId, theme: winit::window::Theme) {
        if let Some(entry) = self.windows.get(id) {
            let _ = entry.event_tx.send(WindowEvent::ThemeChanged {
                scheme: system_scheme_from_winit(theme),
            });
        }
    }

    fn handle_moved(
        &mut self,
        id: WindowId,
        session_id: WindowSessionId,
        position: PhysicalPosition<i32>,
    ) {
        let Some(entry) = self.windows.get(id) else {
            return;
        };
        let scale_factor = entry.window.scale_factor();
        let logical = position.to_logical::<f64>(scale_factor);
        {
            let mut store = self.session_store.write();
            store.update_position(
                session_id,
                Some(WindowPosition::new(
                    logical.x.round() as i32,
                    logical.y.round() as i32,
                )),
            );
            store.update_monitor(
                session_id,
                entry
                    .window
                    .current_monitor()
                    .map(|monitor| Self::monitor_identity(&monitor)),
            );
            store.update_presentation(
                session_id,
                Self::presentation_for_window(entry.window.as_ref()),
            );
        }
        self.notify_session_observer();
        // If the move took the window onto another monitor, the window
        // task's frame interval is now stale: refresh the display first,
        // since the frame interval reads its native period (S-06). `Moved`
        // fires for every step of a drag; only a changed interval is
        // forwarded.
        if log_display_change_if_new(entry.window.as_ref(), &entry.last_display_info) {
            note_display_changed(entry);
        }
        send_frame_interval_if_changed(entry);
    }

    fn handle_cursor_moved(&mut self, id: WindowId, position: PhysicalPosition<f64>) {
        let timestamp = self.event_clock.stamp(OsInputKind::Pointer);
        let Some(entry) = self.windows.get(id) else {
            return;
        };
        let scale_factor = entry.window.scale_factor();
        let logical: winit::dpi::LogicalPosition<f64> = position.to_logical(scale_factor);
        let (lx, ly) = (logical.x as f32, logical.y as f32);
        self.cursor_positions.insert(id, (lx, ly));

        let _ = entry
            .event_tx
            .send(WindowEvent::Input(InputEvent::MouseMoved {
                x: lx,
                y: ly,
                timestamp,
            }));
    }

    fn handle_mouse_input(
        &mut self,
        id: WindowId,
        state: winit::event::ElementState,
        button: winit::event::MouseButton,
    ) {
        let timestamp = self.event_clock.stamp(OsInputKind::Button);
        let (x, y) = self
            .cursor_positions
            .get(&id)
            .copied()
            .unwrap_or((0.0, 0.0));
        let pressed = matches!(state, winit::event::ElementState::Pressed);
        let mouse_button: MouseButton = button.into();

        if let Some(entry) = self.windows.get(id) {
            let _ = entry
                .event_tx
                .send(WindowEvent::Input(InputEvent::MouseButton {
                    button: mouse_button,
                    pressed,
                    modifiers: self.current_modifiers,
                    x,
                    y,
                    timestamp,
                }));
        }
    }

    /// Route a winit `MouseWheel` event to either a discrete pointer signal or
    /// an ordered direct-plus-momentum sequence envelope.
    ///
    /// # Classification heuristic
    ///
    /// Winit collapses three platform inputs into `MouseWheel`:
    ///
    /// 1. Discrete mouse-wheel ticks — always
    ///    [`winit::event::MouseScrollDelta::LineDelta`] on every
    ///    platform. `phase` is hardcoded to
    ///    [`winit::event::TouchPhase::Moved`] on Windows/X11; macOS
    ///    falls through to `Moved` for a regular wheel because neither
    ///    the NSEvent `phase()` nor `momentumPhase()` are set.
    /// 2. Trackpad / precision-scroll deltas without a direct finger
    ///    lifecycle — [`winit::event::MouseScrollDelta::PixelDelta`]. On
    ///    macOS, winit maps momentum-phase Began/Ended to
    ///    `TouchPhase::Started/Ended`, so the OS tail is itself phase-shaped.
    /// 3. Trackpad pan/zoom with explicit lifecycle —
    ///    `PixelDelta` with `TouchPhase::Started/Ended/Cancelled`.
    ///    macOS produces this on a two-finger swipe (see
    ///    `platform_impl/macos/view.rs` — `scrollWheel:` maps NSEvent
    ///    `phase` Began→Started and Ended→Ended).
    ///
    /// We treat the direct finger part of case (3) as a stateful gesture: a
    /// `Started` opens a latch, subsequent `PixelDelta` events become Updates,
    /// and `Ended`/`Cancelled` closes it. An adjacent macOS momentum sequence
    /// retains its pointer-signal payload but carries the direct sequence's
    /// stable ID and an explicit momentum phase. The container can therefore
    /// keep source ownership without opening a second gesture latch or seeding
    /// duplicate synthetic decay.
    ///
    /// ## Platform support
    ///
    /// - **macOS:** full gesture support (trackpad two-finger swipe →
    ///   `PointerGestureEvent`; regular mouse wheel →
    ///   `PointerSignalEvent::Scroll`).
    /// - **Wayland:** partial — emits PixelDelta plus phase, so this
    ///   heuristic should fire on libinput trackpad gestures, though
    ///   that path is untested here.
    /// - **Windows / X11:** wheel-only. `LineDelta + Moved` always
    ///   routes to the discrete signal channel.
    fn handle_mouse_wheel(
        &mut self,
        id: WindowId,
        delta: winit::event::MouseScrollDelta,
        phase: winit::event::TouchPhase,
    ) {
        let (x, y) = self
            .cursor_positions
            .get(&id)
            .copied()
            .unwrap_or((0.0, 0.0));
        let timestamp = self.event_clock.stamp(OsInputKind::Wheel);
        let Some(scale_factor) = self
            .windows
            .get(id)
            .map(|entry| entry.window.scale_factor())
        else {
            return;
        };
        let scroll_delta = logical_scroll_delta(delta, scale_factor);
        let dispatch = self.mouse_wheel_sequences.entry(id).or_default().classify(
            &delta,
            phase,
            timestamp.instant,
        );

        if let Some(entry) = self.windows.get(id) {
            for output in mouse_wheel_outputs(dispatch, scroll_delta, x, y, timestamp) {
                let event = match output {
                    MouseWheelOutput::Signal(signal) => WindowEvent::PointerSignal(signal),
                    MouseWheelOutput::Sequence(sequence) => WindowEvent::WheelSequence(sequence),
                };
                let _ = entry.event_tx.send(event);
            }
        }
    }

    /// Trackpad pinch-to-zoom gesture (macOS).
    ///
    /// Winit emits this through a dedicated path — `magnifyWithEvent:`
    /// in the macOS platform impl. We route it to the stateful
    /// pointer-gesture channel as a pan-zoom with non-zero
    /// `scale_delta` and zero pan, translating Started/Ended/Cancelled into
    /// the latch lifecycle so a pinch behaves like a `PanZoom*` gesture
    /// from the container's perspective.
    ///
    /// The wheel-side [`MouseWheelSequence`] tracker is intentionally
    /// NOT mutated here: the container owns one source-tagged direct-gesture
    /// latch and resolves overlap between a pinch and concurrent wheel-pan by
    /// cancelling the previous owner before routing the second `Start`. The
    /// tracker is purely a wheel-side classifier for `PixelDelta + Moved`
    /// events.
    fn handle_pinch_gesture(&mut self, id: WindowId, delta: f64, phase: winit::event::TouchPhase) {
        let (x, y) = self
            .cursor_positions
            .get(&id)
            .copied()
            .unwrap_or((0.0, 0.0));
        let timestamp = self.event_clock.stamp(OsInputKind::Magnify);

        let event = match phase {
            winit::event::TouchPhase::Started => {
                PointerGestureEvent::PanZoomStart { x, y, timestamp }
            }
            winit::event::TouchPhase::Moved => PointerGestureEvent::PanZoomUpdate {
                pan_delta: (0.0, 0.0),
                scale_delta: delta as f32,
                x,
                y,
                timestamp,
            },
            winit::event::TouchPhase::Ended => PointerGestureEvent::PanZoomEnd { x, y, timestamp },
            winit::event::TouchPhase::Cancelled => {
                PointerGestureEvent::PanZoomCancel { x, y, timestamp }
            }
        };

        if let Some(entry) = self.windows.get(id) {
            let _ = entry.event_tx.send(WindowEvent::PointerGesture(event));
        }
    }

    fn handle_cursor_entered(&mut self, id: WindowId) {
        let timestamp = self.event_clock.stamp(OsInputKind::Entered);
        if let Some(entry) = self.windows.get(id) {
            let event = Self::window_pointer_entered_event(timestamp);
            let _ = entry.event_tx.send(WindowEvent::Input(event));
        }
    }

    fn handle_cursor_left(&mut self, id: WindowId) {
        let timestamp = self.event_clock.stamp(OsInputKind::Exited);
        self.cursor_positions.remove(&id);
        if let Some(sequence) = self.mouse_wheel_sequences.get_mut(&id) {
            sequence.reset();
        }
        if let Some(entry) = self.windows.get(id) {
            let _ = entry
                .event_tx
                .send(WindowEvent::Input(InputEvent::MouseLeft { timestamp }));
        }
    }

    fn handle_keyboard_input(&mut self, id: WindowId, key_event: winit::event::KeyEvent) {
        let timestamp = self.event_clock.stamp(OsInputKind::Key);
        let winit::event::KeyEvent {
            physical_key,
            logical_key,
            text,
            state,
            repeat,
            ..
        } = key_event;
        let key: Key = logical_key.into();
        let physical_key: PhysicalKey = physical_key.into();
        let text = text.map(|s| s.to_string());
        let event_modifiers = Self::modifiers_after_key_event(self.current_modifiers, &key, state);
        self.current_modifiers = event_modifiers;

        let keyboard_event = match state {
            winit::event::ElementState::Pressed => KeyboardEvent::Pressed {
                key,
                physical_key,
                modifiers: event_modifiers,
                repeat,
                text,
            },
            winit::event::ElementState::Released => KeyboardEvent::Released {
                key,
                physical_key,
                modifiers: event_modifiers,
            },
        };

        if let Some(entry) = self.windows.get(id) {
            let _ = entry
                .event_tx
                .send(WindowEvent::Input(InputEvent::Keyboard {
                    event: keyboard_event,
                    timestamp,
                }));
        }
    }

    fn handle_ime(&mut self, id: WindowId, ime: Ime) {
        let timestamp = self.event_clock.stamp(OsInputKind::Ime);
        let Some(entry) = self.windows.get(id) else {
            return;
        };
        let input = match ime {
            Ime::Preedit(preedit, cursor) => InputEvent::ImeComposition {
                preedit,
                cursor,
                timestamp,
            },
            Ime::Commit(text) => InputEvent::ImeCommit { text, timestamp },
            Ime::Enabled => InputEvent::ImeEnabled { timestamp },
            Ime::Disabled => InputEvent::ImeDisabled { timestamp },
        };
        let _ = entry.event_tx.send(WindowEvent::Input(input));
    }

    fn handle_focused(&mut self, id: WindowId, session_id: WindowSessionId, focused: bool) {
        if focused {
            self.session_store
                .write()
                .set_focused_session(Some(session_id));
        } else {
            self.session_store.write().set_focused_session(None);
            if let Some(sequence) = self.mouse_wheel_sequences.get_mut(&id) {
                sequence.reset();
            }
        }
        if let Some(window) = self.windows.get(id).map(|entry| entry.window.clone()) {
            self.update_session_window_state(session_id, window.as_ref());
        } else {
            self.notify_session_observer();
        }

        if let Some(entry) = self.windows.get(id) {
            // Receive time: a focus change is a notification, not an input event.
            let timestamp = EventTimestamp::now();
            let event = if focused {
                InputEvent::WindowFocusGained { timestamp }
            } else {
                InputEvent::WindowFocusLost { timestamp }
            };
            let _ = entry.event_tx.send(WindowEvent::Input(event));
            if focused {
                // Receive time: the pointer enters with the focus change.
                let event = Self::window_pointer_entered_event(EventTimestamp::now());
                let _ = entry.event_tx.send(WindowEvent::Input(event));
            }
        }
    }

    /// OS file-drop — a path was dragged onto the window from another
    /// application (Finder, Explorer, etc.).
    fn handle_dropped_file(&self, id: WindowId, path: std::path::PathBuf) {
        let (x, y) = self
            .cursor_positions
            .get(&id)
            .copied()
            .unwrap_or((0.0, 0.0));
        if let Some(entry) = self.windows.get(id) {
            let _ = entry
                .event_tx
                .send(WindowEvent::Input(InputEvent::FileDropped {
                    path,
                    x,
                    y,
                    // Receive time: a drop is a drag callback, not an input event.
                    timestamp: EventTimestamp::now(),
                }));
        }
    }

    fn close_session(&mut self, session_id: WindowSessionId) -> Result<(), WindowError> {
        let id = self.session_window_id(session_id)?;
        self.release_window(id);
        #[cfg(feature = "testing")]
        crate::window::injector::unregister(session_id);
        self.cursor_positions.remove(&id);
        self.mouse_wheel_sequences.remove(&id);
        self.session_store.write().mark_closed(session_id);
        self.notify_session_observer();

        let _ = self
            .channels
            .control_tx
            .send(AppControlEvent::WindowClosed { session_id });
        Ok(())
    }

    fn focus_session(&self, session_id: WindowSessionId) -> Result<(), WindowError> {
        let id = self.session_window_id(session_id)?;
        if let Some(entry) = self.windows.get(id) {
            Self::focus_window_with_attention(entry.window.as_ref());
            Ok(())
        } else {
            Err(WindowError::MissingSession(session_id))
        }
    }

    fn session_window_id(&self, session_id: WindowSessionId) -> Result<WindowId, WindowError> {
        let record = { self.session_store.read().record(session_id) };
        match record {
            Some(record) if record.state == WindowSessionState::Open => record
                .window_id
                .ok_or(WindowError::MissingSession(session_id)),
            Some(_) => Err(WindowError::ClosedSession(session_id)),
            None => Err(WindowError::MissingSession(session_id)),
        }
    }
}

/// The exit notice of a window's UI thread: the ended thread wakes the
/// host, whose `about_to_wait` then prunes the closed window at once
/// instead of at the next OS event. A latch already pending means the host
/// has a wake still to handle, and that turn prunes. After `run_app`
/// returned (the exit join) the wake reads `Closed`, or finds the latch
/// still pending and does nothing; either is harmless: the join drops the
/// window itself.
fn window_exit_notice(commands: AppCommandTx) -> Box<dyn FnOnce() + Send> {
    Box::new(move || {
        let _ = commands.wake();
    })
}

/// Publish the host's `read` of the OS flags; whether either flag changed.
///
/// `false` when the read changed neither flag, so that no window's loop
/// wakes for nothing: the display-options notification also fires for
/// settings that are not Reduce Motion.
fn os_activity_changed(cell: &OsActivityCell, read: crate::platform::OsActivity) -> bool {
    cell.replace(read) != read
}

fn respond_open(response: Option<OpenWindowResponse>, result: Result<WindowHandle, WindowError>) {
    if let Some(response) = response {
        let _ = response.send(result);
    }
}

fn system_scheme_from_winit(theme: winit::window::Theme) -> SystemColorScheme {
    match theme {
        winit::window::Theme::Light => SystemColorScheme::Light,
        winit::window::Theme::Dark => SystemColorScheme::Dark,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MouseWheelDispatch {
    Signal,
    Direct {
        id: WheelSequenceId,
        phase: PointerGesturePhase,
    },
    Momentum {
        id: WheelSequenceId,
        phase: PointerMomentumPhase,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum MouseWheelSequenceState {
    #[default]
    Idle,
    Direct {
        id: WheelSequenceId,
    },
    AwaitingMomentum {
        id: WheelSequenceId,
        ended_at: std::time::Instant,
    },
    MomentumTail {
        id: WheelSequenceId,
        last_sample_at: std::time::Instant,
    },
}

/// Stateful interpreter for winit's shared wheel callback.
///
/// On macOS winit gives `NSEvent::momentumPhase()` priority over the direct
/// touch phase. Momentum Began/Ended therefore arrive as a second
/// `Started`/`Ended` sequence immediately after the finger sequence. KUI keeps
/// one stable identity across the direct transaction and that OS-owned tail,
/// while retaining the tail's component-facing pointer-signal payload. This
/// adjacent-tail interpretation is enabled only on macOS; other backends treat
/// an adjacent `Started` as a new direct gesture because they do not expose
/// this second momentum-phase transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct MouseWheelSequence {
    state: MouseWheelSequenceState,
    next_id: u64,
}

impl MouseWheelSequence {
    fn reset(&mut self) {
        self.state = MouseWheelSequenceState::Idle;
    }

    fn allocate_id(&mut self) -> WheelSequenceId {
        let id = WheelSequenceId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    /// Classify one wheel callback at `at`, the wheel event's time (its
    /// `EventTimestamp::instant`). The hand-off windows measure it against
    /// earlier wheel times this classifier kept, never against the clock.
    fn classify(
        &mut self,
        delta: &winit::event::MouseScrollDelta,
        phase: winit::event::TouchPhase,
        at: std::time::Instant,
    ) -> MouseWheelDispatch {
        self.classify_for_platform(delta, phase, at, cfg!(target_os = "macos"))
    }

    fn classify_for_platform(
        &mut self,
        delta: &winit::event::MouseScrollDelta,
        phase: winit::event::TouchPhase,
        at: std::time::Instant,
        has_phase_shaped_momentum: bool,
    ) -> MouseWheelDispatch {
        if !matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_)) {
            self.state = MouseWheelSequenceState::Idle;
            return MouseWheelDispatch::Signal;
        }

        match self.state {
            MouseWheelSequenceState::Idle => self.classify_idle(phase),
            MouseWheelSequenceState::Direct { id } => self.classify_direct(id, phase, at),
            MouseWheelSequenceState::AwaitingMomentum { id, ended_at } => {
                self.classify_awaiting_momentum(id, ended_at, phase, at, has_phase_shaped_momentum)
            }
            MouseWheelSequenceState::MomentumTail { id, last_sample_at } => {
                self.classify_momentum_tail(id, last_sample_at, phase, at)
            }
        }
    }

    fn start_direct(&mut self) -> MouseWheelDispatch {
        let id = self.allocate_id();
        self.state = MouseWheelSequenceState::Direct { id };
        MouseWheelDispatch::Direct {
            id,
            phase: PointerGesturePhase::Start,
        }
    }

    fn classify_idle(&mut self, phase: winit::event::TouchPhase) -> MouseWheelDispatch {
        if phase == winit::event::TouchPhase::Started {
            self.start_direct()
        } else {
            MouseWheelDispatch::Signal
        }
    }

    fn classify_direct(
        &mut self,
        id: WheelSequenceId,
        phase: winit::event::TouchPhase,
        at: std::time::Instant,
    ) -> MouseWheelDispatch {
        use winit::event::TouchPhase;
        match phase {
            TouchPhase::Started => self.start_direct(),
            TouchPhase::Moved => MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::Update,
            },
            TouchPhase::Ended => {
                self.state = MouseWheelSequenceState::AwaitingMomentum { id, ended_at: at };
                MouseWheelDispatch::Direct {
                    id,
                    phase: PointerGesturePhase::End,
                }
            }
            TouchPhase::Cancelled => {
                self.state = MouseWheelSequenceState::Idle;
                MouseWheelDispatch::Direct {
                    id,
                    phase: PointerGesturePhase::Cancel,
                }
            }
        }
    }

    fn classify_awaiting_momentum(
        &mut self,
        id: WheelSequenceId,
        ended_at: std::time::Instant,
        phase: winit::event::TouchPhase,
        at: std::time::Instant,
        has_phase_shaped_momentum: bool,
    ) -> MouseWheelDispatch {
        use winit::event::TouchPhase;
        let in_handoff_window = has_phase_shaped_momentum
            && at.saturating_duration_since(ended_at) <= MOMENTUM_PHASE_HANDOFF_WINDOW;
        if !in_handoff_window {
            return if phase == TouchPhase::Started {
                self.start_direct()
            } else {
                self.state = MouseWheelSequenceState::Idle;
                MouseWheelDispatch::Signal
            };
        }

        match phase {
            TouchPhase::Started | TouchPhase::Moved => {
                self.state = MouseWheelSequenceState::MomentumTail {
                    id,
                    last_sample_at: at,
                };
                MouseWheelDispatch::Momentum {
                    id,
                    phase: PointerMomentumPhase::Start,
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.state = MouseWheelSequenceState::Idle;
                Self::momentum_terminal(id, phase)
            }
        }
    }

    fn classify_momentum_tail(
        &mut self,
        id: WheelSequenceId,
        last_sample_at: std::time::Instant,
        phase: winit::event::TouchPhase,
        at: std::time::Instant,
    ) -> MouseWheelDispatch {
        use winit::event::TouchPhase;
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.state = MouseWheelSequenceState::Idle;
            return Self::momentum_terminal(id, phase);
        }
        if at.saturating_duration_since(last_sample_at) > MOMENTUM_PHASE_HANDOFF_WINDOW {
            return if phase == TouchPhase::Started {
                self.start_direct()
            } else {
                self.state = MouseWheelSequenceState::Idle;
                MouseWheelDispatch::Signal
            };
        }

        match phase {
            TouchPhase::Started | TouchPhase::Moved => {
                self.state = MouseWheelSequenceState::MomentumTail {
                    id,
                    last_sample_at: at,
                };
                MouseWheelDispatch::Momentum {
                    id,
                    phase: PointerMomentumPhase::Update,
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => unreachable!("handled above"),
        }
    }

    fn momentum_terminal(
        id: WheelSequenceId,
        phase: winit::event::TouchPhase,
    ) -> MouseWheelDispatch {
        debug_assert!(matches!(
            phase,
            winit::event::TouchPhase::Ended | winit::event::TouchPhase::Cancelled
        ));
        MouseWheelDispatch::Momentum {
            id,
            phase: if phase == winit::event::TouchPhase::Ended {
                PointerMomentumPhase::End
            } else {
                PointerMomentumPhase::Cancel
            },
        }
    }
}

#[derive(Debug, Clone)]
enum MouseWheelOutput {
    Signal(PointerSignalEvent),
    Sequence(WheelSequenceEvent),
}

/// Materialize the already-classified callback into KUI channel events.
/// A non-zero Started delta produces Start followed immediately by Update;
/// winit forwards the platform's scrolling magnitude unchanged and does not
/// guarantee that a Started callback carries zero motion.
fn mouse_wheel_outputs(
    dispatch: MouseWheelDispatch,
    delta: ScrollDelta,
    x: f32,
    y: f32,
    timestamp: EventTimestamp,
) -> smallvec::SmallVec<[MouseWheelOutput; 2]> {
    let mut outputs = smallvec::SmallVec::new();
    let (dx, dy) = delta.content_delta_pixels();
    match dispatch {
        MouseWheelDispatch::Signal => {
            outputs.push(MouseWheelOutput::Signal(PointerSignalEvent::Scroll {
                delta,
                x,
                y,
                timestamp,
            }));
        }
        MouseWheelDispatch::Direct { id, phase } => {
            let event = match phase {
                PointerGesturePhase::Start => PointerGestureEvent::PanZoomStart { x, y, timestamp },
                PointerGesturePhase::Update => PointerGestureEvent::PanZoomUpdate {
                    pan_delta: (dx, dy),
                    scale_delta: 0.0,
                    x,
                    y,
                    timestamp,
                },
                PointerGesturePhase::End => PointerGestureEvent::PanZoomEnd { x, y, timestamp },
                PointerGesturePhase::Cancel => {
                    PointerGestureEvent::PanZoomCancel { x, y, timestamp }
                }
            };
            outputs.push(MouseWheelOutput::Sequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Direct(event),
            }));
            if phase == PointerGesturePhase::Start && (dx != 0.0 || dy != 0.0) {
                outputs.push(MouseWheelOutput::Sequence(WheelSequenceEvent {
                    id,
                    kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomUpdate {
                        pan_delta: (dx, dy),
                        scale_delta: 0.0,
                        x,
                        y,
                        timestamp,
                    }),
                }));
            }
        }
        MouseWheelDispatch::Momentum { id, phase } => {
            outputs.push(MouseWheelOutput::Sequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                    signal: PointerSignalEvent::Scroll {
                        delta,
                        x,
                        y,
                        timestamp,
                    },
                    phase,
                }),
            }));
        }
    }
    outputs
}

/// Normalize a winit wheel delta into KUI's coordinate contract.
///
/// Winit's macOS backend converts precise scroll deltas to physical pixels;
/// KUI layout, pointer positions, and scroll offsets are logical pixels. Lines
/// are unitless and therefore pass through unchanged.
#[inline]
fn logical_scroll_delta(delta: winit::event::MouseScrollDelta, scale_factor: f64) -> ScrollDelta {
    match delta {
        winit::event::MouseScrollDelta::PixelDelta(pos) => {
            let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
                scale_factor
            } else {
                1.0
            };
            ScrollDelta::Pixels {
                x: pos.x / scale_factor,
                y: pos.y / scale_factor,
            }
        }
        winit::event::MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Lines { x, y },
    }
}

/// The position of display `id` among `ids`, the monitors' system display
/// ids in winit's order.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn display_index(ids: impl IntoIterator<Item = u32>, id: u32) -> Option<usize> {
    ids.into_iter().position(|candidate| candidate == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The display-options notification also fires for settings that are
    /// neither flag (increase contrast, reduce transparency): such a read
    /// wakes no window.
    #[test]
    fn an_os_notification_that_changes_no_flag_reaches_no_window() {
        for low_power in [false, true] {
            for reduce_motion in [false, true] {
                let held = crate::platform::OsActivity {
                    low_power,
                    reduce_motion,
                };
                let cell = OsActivityCell::default();
                cell.store(held);
                assert!(!os_activity_changed(&cell, held), "{held:?}");
                assert_eq!(cell.load(), held);
            }
        }
    }

    /// The flags the windows read are the host's own read, taken after the
    /// notification, whatever was published before it: a changed read is
    /// published, and the host then wakes every window (DLH-i).
    #[test]
    fn an_os_notification_fans_out_the_hosts_read_and_publishes_it() {
        let cell = OsActivityCell::default();
        cell.store(crate::platform::OsActivity {
            low_power: true,
            reduce_motion: false,
        });
        let read = crate::platform::OsActivity {
            low_power: true,
            reduce_motion: true,
        };
        assert!(os_activity_changed(&cell, read));
        assert_eq!(cell.load(), read, "every window's loop reads the read");
    }

    /// Counts host wakes; a `closed` one fails each as winit's proxy does
    /// after `run_app` returned.
    struct CountingHostWaker {
        wakes: std::sync::atomic::AtomicUsize,
        closed: bool,
    }

    impl CountingHostWaker {
        fn new(closed: bool) -> Arc<Self> {
            Arc::new(Self {
                wakes: std::sync::atomic::AtomicUsize::new(0),
                closed,
            })
        }

        fn wakes(&self) -> usize {
            self.wakes.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl HostWaker for CountingHostWaker {
        fn wake(&self) -> Result<(), HostClosed> {
            self.wakes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.closed { Err(HostClosed) } else { Ok(()) }
        }
    }

    /// A window's exit notice wakes the host once through the command latch
    /// and enqueues nothing, so the turn it wakes only prunes. A second
    /// notice while that wake is pending rides on it.
    #[test]
    fn a_window_s_exit_notice_wakes_the_host_once_and_enqueues_nothing() {
        let waker = CountingHostWaker::new(false);
        let (commands, mut receiver) = crate::event::wake_queue::host_channel::<AppCommand>(
            1,
            Arc::clone(&waker) as Arc<dyn HostWaker>,
        );
        window_exit_notice(commands.clone())();
        assert_eq!(waker.wakes(), 1, "one proxy wake");
        assert!(receiver.try_next().is_none(), "nothing enqueued");
        window_exit_notice(commands)();
        assert_eq!(waker.wakes(), 1, "the pending wake covers a second notice");
    }

    /// After `run_app` returned the notice's wake reads `Closed`: it does
    /// not panic, and it leaves the latch re-armed rather than pending.
    #[test]
    fn a_window_s_exit_notice_after_the_event_loop_closed_leaves_the_latch_armed() {
        let waker = CountingHostWaker::new(true);
        let (commands, _receiver) = crate::event::wake_queue::host_channel::<AppCommand>(
            1,
            Arc::clone(&waker) as Arc<dyn HostWaker>,
        );
        window_exit_notice(commands.clone())();
        window_exit_notice(commands)();
        assert_eq!(
            waker.wakes(),
            2,
            "the second notice found the latch re-armed and asked the proxy again"
        );
    }

    /// A drag sends one `Moved` per step, all on the same display.
    #[test]
    fn an_unchanged_frame_interval_is_not_sent_again() {
        let panel = frame_interval_from_millihertz(120_000).expect("120 Hz");
        let external = frame_interval_from_millihertz(75_000).expect("75 Hz");
        let last = Cell::new(Some(panel));
        let sent = RefCell::new(Vec::new());
        let deliver = |interval| {
            sent.borrow_mut().push(interval);
            true
        };

        forward_frame_interval(&last, panel, deliver);
        assert!(
            sent.borrow().is_empty(),
            "the window task was created with this interval"
        );

        forward_frame_interval(&last, external, deliver);
        forward_frame_interval(&last, external, deliver);
        forward_frame_interval(&last, external, deliver);
        assert_eq!(*sent.borrow(), [external], "one send per display change");
        assert_eq!(last.get(), Some(external));

        forward_frame_interval(&last, panel, deliver);
        assert_eq!(*sent.borrow(), [external, panel], "moving back is a change");
    }

    /// The window queue can be full. The interval must not be recorded as
    /// delivered then, or no later event would send it.
    #[test]
    fn a_refused_frame_interval_is_sent_again_on_the_next_event() {
        let panel = frame_interval_from_millihertz(120_000).expect("120 Hz");
        let external = frame_interval_from_millihertz(75_000).expect("75 Hz");
        let last = Cell::new(Some(panel));
        let attempts = Cell::new(0_u32);

        forward_frame_interval(&last, external, |_| {
            attempts.set(attempts.get() + 1);
            false
        });
        assert_eq!(last.get(), Some(panel), "a refused send is not recorded");

        forward_frame_interval(&last, external, |_| {
            attempts.set(attempts.get() + 1);
            true
        });
        assert_eq!(attempts.get(), 2, "the next event tried again");
        assert_eq!(last.get(), Some(external));

        let unseeded = Cell::new(None);
        forward_frame_interval(&unseeded, panel, |_| true);
        assert_eq!(unseeded.get(), Some(panel), "an unknown interval is sent");
    }

    #[test]
    fn pixel_scroll_delta_is_converted_to_logical_pixels() {
        let delta = logical_scroll_delta(
            winit::event::MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(
                24.0, -10.0,
            )),
            2.0,
        );

        assert_eq!(delta, ScrollDelta::Pixels { x: 12.0, y: -5.0 });
        assert_eq!(delta.content_delta_pixels(), (12.0, -5.0));
    }

    #[test]
    fn line_scroll_delta_is_independent_of_scale_factor() {
        assert_eq!(
            logical_scroll_delta(winit::event::MouseScrollDelta::LineDelta(1.5, -2.0), 2.0,),
            ScrollDelta::Lines { x: 1.5, y: -2.0 }
        );
    }

    #[test]
    fn mouse_wheel_classifier_preserves_one_id_across_macos_momentum_tail() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let line = MouseScrollDelta::LineDelta(0.0, -1.0);
        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let mut classify =
            |delta, phase, at| sequence.classify_for_platform(delta, phase, at, true);
        let id = WheelSequenceId(0);

        assert_eq!(
            classify(&line, TouchPhase::Started, t0),
            MouseWheelDispatch::Signal,
        );
        assert_eq!(
            classify(&pixel, TouchPhase::Started, t0),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::Start,
            },
        );
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Moved,
                t0 + std::time::Duration::from_millis(8),
            ),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::Update,
            },
        );
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Ended,
                t0 + std::time::Duration::from_millis(16),
            ),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::End,
            },
        );

        // winit 0.30's macOS backend prioritizes NSEvent.momentumPhase():
        // momentum Began/Ended are surfaced as Started/Ended, not Moved.
        // The OS-owned tail remains correlated to its direct source.
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(17),
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Start,
            },
        );
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Moved,
                t0 + std::time::Duration::from_millis(25),
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Update,
            },
        );
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Ended,
                t0 + std::time::Duration::from_millis(33),
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::End,
            },
        );

        // A later, genuine finger gesture starts a new stateful transaction.
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(200),
            ),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(1),
                phase: PointerGesturePhase::Start,
            },
        );
    }

    #[test]
    fn mouse_wheel_classifier_carries_one_id_across_direct_and_momentum_phases() {
        use crate::component::PointerGesturePhase;
        use crate::event::{PointerMomentumPhase, WheelSequenceId};
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let id = WheelSequenceId(0);

        assert_eq!(
            sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, true),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::Start,
            },
        );
        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Ended,
                t0 + std::time::Duration::from_millis(8),
                true,
            ),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::End,
            },
        );
        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(9),
                true,
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Start,
            },
        );
    }

    #[test]
    fn mouse_wheel_classifier_promotes_first_tail_moved_to_start() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let id = WheelSequenceId(0);

        assert_eq!(
            sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, true),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::Start,
            }
        );
        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Ended,
                t0 + std::time::Duration::from_millis(8),
                true,
            ),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::End,
            }
        );
        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Moved,
                t0 + std::time::Duration::from_millis(9),
                true,
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Start,
            }
        );
    }

    #[test]
    fn mouse_wheel_classifier_treats_repeated_tail_started_as_update() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let id = WheelSequenceId(0);
        let _ = sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, true);
        let _ = sequence.classify_for_platform(
            &pixel,
            TouchPhase::Ended,
            t0 + std::time::Duration::from_millis(8),
            true,
        );
        let _ = sequence.classify_for_platform(
            &pixel,
            TouchPhase::Started,
            t0 + std::time::Duration::from_millis(9),
            true,
        );

        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(17),
                true,
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Update,
            }
        );
    }

    #[test]
    fn mouse_wheel_classifier_emits_terminal_tail_without_began_sample() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let id = WheelSequenceId(0);
        let _ = sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, true);
        let _ = sequence.classify_for_platform(
            &pixel,
            TouchPhase::Ended,
            t0 + std::time::Duration::from_millis(8),
            true,
        );

        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Cancelled,
                t0 + std::time::Duration::from_millis(9),
                true,
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Cancel,
            }
        );
    }

    #[test]
    fn timed_out_awaiting_momentum_samples_become_fresh_signals() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();

        for terminal in [TouchPhase::Moved, TouchPhase::Ended] {
            let mut sequence = MouseWheelSequence::default();
            let _ = sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, true);
            let _ = sequence.classify_for_platform(
                &pixel,
                TouchPhase::Ended,
                t0 + std::time::Duration::from_millis(8),
                true,
            );
            assert_eq!(
                sequence.classify_for_platform(
                    &pixel,
                    terminal,
                    t0 + MOMENTUM_PHASE_HANDOFF_WINDOW + std::time::Duration::from_millis(9),
                    true,
                ),
                MouseWheelDispatch::Signal
            );
            assert_eq!(
                sequence.classify_for_platform(
                    &pixel,
                    TouchPhase::Moved,
                    t0 + MOMENTUM_PHASE_HANDOFF_WINDOW + std::time::Duration::from_millis(10),
                    true,
                ),
                MouseWheelDispatch::Signal,
                "an expired tail terminal must return the classifier to idle"
            );
        }
    }

    #[test]
    fn timed_out_active_momentum_moved_becomes_one_fresh_signal() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let _ = sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, true);
        let _ = sequence.classify_for_platform(
            &pixel,
            TouchPhase::Ended,
            t0 + std::time::Duration::from_millis(8),
            true,
        );
        let _ = sequence.classify_for_platform(
            &pixel,
            TouchPhase::Moved,
            t0 + std::time::Duration::from_millis(9),
            true,
        );

        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Moved,
                t0 + MOMENTUM_PHASE_HANDOFF_WINDOW + std::time::Duration::from_millis(10),
                true,
            ),
            MouseWheelDispatch::Signal
        );
        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Moved,
                t0 + MOMENTUM_PHASE_HANDOFF_WINDOW + std::time::Duration::from_millis(11),
                true,
            ),
            MouseWheelDispatch::Signal,
            "the expired active tail must be forgotten after one signal"
        );
    }

    #[test]
    fn active_momentum_terminal_keeps_identity_after_quiet_gap() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let id = WheelSequenceId(0);
        let _ = sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, true);
        let _ = sequence.classify_for_platform(
            &pixel,
            TouchPhase::Ended,
            t0 + std::time::Duration::from_millis(8),
            true,
        );
        let _ = sequence.classify_for_platform(
            &pixel,
            TouchPhase::Moved,
            t0 + std::time::Duration::from_millis(9),
            true,
        );

        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Ended,
                t0 + MOMENTUM_PHASE_HANDOFF_WINDOW + std::time::Duration::from_millis(10),
                true,
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::End,
            },
            "an active OS tail terminal must close its acquired sequence"
        );
    }

    #[test]
    fn restarted_direct_started_allocates_new_sequence_id() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let _ = sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, false);

        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(1),
                false,
            ),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(1),
                phase: PointerGesturePhase::Start,
            }
        );
    }

    #[test]
    fn mouse_wheel_outputs_preserve_each_nonzero_momentum_delta_once() {
        let timestamp = EventTimestamp::now();
        let outputs = mouse_wheel_outputs(
            MouseWheelDispatch::Momentum {
                id: WheelSequenceId(12),
                phase: PointerMomentumPhase::Update,
            },
            ScrollDelta::Pixels { x: 3.0, y: -4.0 },
            10.0,
            20.0,
            timestamp,
        );

        assert!(matches!(
            outputs.as_slice(),
            [MouseWheelOutput::Sequence(WheelSequenceEvent {
                id: WheelSequenceId(12),
                kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                    signal: PointerSignalEvent::Scroll {
                        delta: ScrollDelta::Pixels { x: 3.0, y: -4.0 },
                        x: 10.0,
                        y: 20.0,
                        ..
                    },
                    phase: PointerMomentumPhase::Update,
                }),
            })]
        ));
    }

    #[test]
    fn mouse_wheel_classifier_recovers_when_macos_omits_momentum_end() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        let mut classify =
            |delta, phase, now| sequence.classify_for_platform(delta, phase, now, true);
        let id = WheelSequenceId(0);
        assert_eq!(
            classify(&pixel, TouchPhase::Started, t0),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::Start,
            },
        );
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Ended,
                t0 + std::time::Duration::from_millis(8),
            ),
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::End,
            },
        );
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(9),
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Start,
            },
        );
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Moved,
                t0 + std::time::Duration::from_millis(17),
            ),
            MouseWheelDispatch::Momentum {
                id,
                phase: PointerMomentumPhase::Update,
            },
        );

        // No momentum End arrives. After a quiet window, the next Started is
        // a genuine new finger transaction and must not remain trapped on the
        // stateless signal channel.
        assert_eq!(
            classify(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(200),
            ),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(1),
                phase: PointerGesturePhase::Start,
            },
        );
    }

    #[test]
    fn non_macos_adjacent_pixel_start_allocates_new_direct_sequence() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        assert_eq!(
            sequence.classify_for_platform(&pixel, TouchPhase::Started, t0, false),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(0),
                phase: PointerGesturePhase::Start,
            },
        );
        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Ended,
                t0 + std::time::Duration::from_millis(8),
                false,
            ),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(0),
                phase: PointerGesturePhase::End,
            },
        );
        assert_eq!(
            sequence.classify_for_platform(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(9),
                false,
            ),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(1),
                phase: PointerGesturePhase::Start,
            },
            "platforms without phase-shaped OS momentum must not lose a rapid new gesture",
        );
    }

    #[test]
    fn mouse_wheel_classifier_resets_after_line_signal() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let line = MouseScrollDelta::LineDelta(0.0, -1.0);
        let t0 = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        assert_eq!(
            sequence.classify(&pixel, TouchPhase::Started, t0),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(0),
                phase: PointerGesturePhase::Start,
            },
        );
        assert_eq!(
            sequence.classify(
                &line,
                TouchPhase::Moved,
                t0 + std::time::Duration::from_millis(1),
            ),
            MouseWheelDispatch::Signal,
        );
        assert_eq!(
            sequence.classify(
                &pixel,
                TouchPhase::Moved,
                t0 + std::time::Duration::from_millis(2),
            ),
            MouseWheelDispatch::Signal,
            "a phase-less sample cannot revive the reset trackpad latch",
        );
        assert_eq!(
            sequence.classify(
                &pixel,
                TouchPhase::Started,
                t0 + std::time::Duration::from_millis(3),
            ),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(1),
                phase: PointerGesturePhase::Start,
            },
        );
    }

    #[test]
    fn nonzero_direct_gesture_start_preserves_its_first_delta() {
        let timestamp = EventTimestamp::now();
        let id = WheelSequenceId(7);
        let outputs = mouse_wheel_outputs(
            MouseWheelDispatch::Direct {
                id,
                phase: PointerGesturePhase::Start,
            },
            ScrollDelta::Pixels { x: 3.0, y: -4.0 },
            10.0,
            20.0,
            timestamp,
        );

        assert_eq!(outputs.len(), 2);
        assert!(matches!(
            outputs[0],
            MouseWheelOutput::Sequence(WheelSequenceEvent {
                id: event_id,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomStart {
                    x: 10.0,
                    y: 20.0,
                    ..
                }),
            }) if event_id == id
        ));
        assert!(matches!(
            outputs[1],
            MouseWheelOutput::Sequence(WheelSequenceEvent {
                id: event_id,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomUpdate {
                    pan_delta: (3.0, -4.0),
                    scale_delta: 0.0,
                    x: 10.0,
                    y: 20.0,
                    ..
                }),
            }) if event_id == id
        ));
    }

    #[test]
    fn cancelled_direct_gesture_emits_cancel_not_end() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let now = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        assert_eq!(
            sequence.classify(&pixel, TouchPhase::Started, now),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(0),
                phase: PointerGesturePhase::Start,
            },
        );
        let dispatch = sequence.classify(
            &pixel,
            TouchPhase::Cancelled,
            now + std::time::Duration::from_millis(8),
        );
        assert_eq!(
            dispatch,
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(0),
                phase: PointerGesturePhase::Cancel,
            }
        );

        let outputs = mouse_wheel_outputs(
            dispatch,
            ScrollDelta::Pixels { x: 0.0, y: 0.0 },
            10.0,
            20.0,
            EventTimestamp::now(),
        );
        assert!(matches!(
            outputs.as_slice(),
            [MouseWheelOutput::Sequence(WheelSequenceEvent {
                id: WheelSequenceId(0),
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomCancel {
                    x: 10.0,
                    y: 20.0,
                    ..
                }),
            })]
        ));
    }

    #[test]
    fn mouse_wheel_sequence_reset_prevents_post_leave_moved_from_reviving_old_id() {
        use winit::event::{MouseScrollDelta, TouchPhase};

        let pixel = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -1.0));
        let now = std::time::Instant::now();
        let mut sequence = MouseWheelSequence::default();
        assert_eq!(
            sequence.classify(&pixel, TouchPhase::Started, now),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(0),
                phase: PointerGesturePhase::Start,
            },
        );

        sequence.reset();
        assert_eq!(
            sequence.classify(
                &pixel,
                TouchPhase::Moved,
                now + std::time::Duration::from_millis(1),
            ),
            MouseWheelDispatch::Signal,
            "post-focus Moved must not revive the old gesture",
        );
        assert_eq!(
            sequence.classify(
                &pixel,
                TouchPhase::Started,
                now + std::time::Duration::from_millis(2),
            ),
            MouseWheelDispatch::Direct {
                id: WheelSequenceId(1),
                phase: PointerGesturePhase::Start,
            },
        );
    }

    #[test]
    fn modifier_key_events_update_tracked_shortcut_state() {
        let pressed = AppHandler::modifiers_after_key_event(
            Modifiers::empty(),
            &Key::Named(NamedKey::Super),
            winit::event::ElementState::Pressed,
        );
        assert!(pressed.super_key);

        let released = AppHandler::modifiers_after_key_event(
            pressed,
            &Key::Named(NamedKey::Super),
            winit::event::ElementState::Released,
        );
        assert!(!released.super_key);
    }

    #[test]
    fn non_modifier_key_events_preserve_tracked_modifier_state() {
        let mut modifiers = Modifiers::empty();
        modifiers.control = true;

        let after = AppHandler::modifiers_after_key_event(
            modifiers,
            &Key::Character('a'),
            winit::event::ElementState::Pressed,
        );

        assert_eq!(after, modifiers);
    }

    #[test]
    fn window_pointer_entered_event_does_not_reuse_stale_host_position() {
        let timestamp = EventTimestamp::now();
        let event = AppHandler::window_pointer_entered_event(timestamp);

        assert_eq!(event.position(), None);
        assert_eq!(event.timestamp(), timestamp);
    }

    #[test]
    fn window_pointer_entered_event_marks_host_reentry() {
        let timestamp = EventTimestamp::now();
        let event = AppHandler::window_pointer_entered_event(timestamp);

        assert!(matches!(event, InputEvent::WindowPointerEntered { .. }));
        assert_eq!(event.timestamp(), timestamp);
    }

    #[test]
    fn session_observer_runs_with_the_store_lock_released() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::window::shared_window_session_store;

        let store = shared_window_session_store();
        let store_for_observer = Arc::clone(&store);
        let observer_saw_unlocked_store = Arc::new(AtomicBool::new(false));
        let saw_unlocked = Arc::clone(&observer_saw_unlocked_store);
        // The persistence observer (client-app writes sessions to disk in
        // it) must run with the store lock RELEASED: it may block on I/O
        // or need the store again. `try_write` fails while ANY guard —
        // including the snapshotting read — is still held.
        let observer: WindowSessionChangeHandler = Arc::new(move |_snapshot| {
            saw_unlocked.store(store_for_observer.try_write().is_some(), Ordering::SeqCst);
        });

        AppHandler::notify_observer_with_snapshot(&store, &observer);

        assert!(
            observer_saw_unlocked_store.load(Ordering::SeqCst),
            "the session-store read lock must drop before the observer runs",
        );
    }

    #[test]
    fn frame_interval_for_60hz_round_trips_to_one_sixtieth_of_a_second() {
        // 60 Hz = 60_000 mHz → 1000 ms / 60_000 = 16.666... ms
        let interval = frame_interval_from_millihertz(60_000).expect("60 Hz is valid");
        let micros = interval.as_micros();
        // Allow 1 µs of float-conversion slack.
        assert!(
            (16_665..=16_667).contains(&micros),
            "expected ~16_666 µs, got {micros}"
        );
    }

    #[test]
    fn frame_interval_for_120hz_promotion_is_8333_micros() {
        // 120 Hz = 120_000 mHz → 1000 ms / 120_000 = 8.333... ms
        let interval = frame_interval_from_millihertz(120_000).expect("120 Hz is valid");
        let micros = interval.as_micros();
        assert!(
            (8_332..=8_334).contains(&micros),
            "expected ~8_333 µs, got {micros}"
        );
    }

    #[test]
    fn frame_interval_for_240hz_is_4167_micros() {
        let micros = frame_interval_from_millihertz(240_000)
            .expect("240 Hz is valid")
            .as_micros();
        assert!(
            (4_166..=4_167).contains(&micros),
            "expected ~4_167 µs, got {micros}"
        );
    }

    /// S-06: the screen's own period seeds the window, and winit's reading
    /// is only the fallback. winit's CVDisplayLink fallback truncates to
    /// whole Hz, so a 59.94 Hz mode reads as 59 Hz there.
    #[test]
    fn the_screen_period_seeds_the_frame_interval_before_winit() {
        let ntsc = Duration::from_nanos(16_683_333);
        assert_eq!(
            preferred_frame_interval(Some(ntsc), || -> Option<u32> {
                panic!("winit is not read when the screen reports a period")
            }),
            Some(ntsc)
        );
        assert_eq!(
            preferred_frame_interval(None, || Some(120_000)),
            frame_interval_from_millihertz(120_000)
        );
        assert_eq!(preferred_frame_interval(None, || Some(0)), None);
        assert_eq!(preferred_frame_interval(None, || None), None);
    }

    #[test]
    fn frame_interval_for_zero_millihertz_is_none() {
        // winit uses 0 as the "no rate reported" marker; we must not
        // produce a Duration of zero (which would imply infinite FPS to
        // the scheduler).
        assert_eq!(frame_interval_from_millihertz(0), None);
    }

    #[test]
    fn frame_interval_for_one_millihertz_does_not_panic() {
        // Minimum non-zero value — guard against divide-by-zero or
        // overflow regressions. 1 mHz = 1000 seconds per frame.
        let interval = frame_interval_from_millihertz(1).expect("1 mHz is non-zero");
        assert_eq!(interval, std::time::Duration::from_secs(1_000));
    }

    /// `WindowOptions::display` picks the monitor with that system id,
    /// wherever winit lists it; an id no monitor has picks none.
    #[test]
    fn a_display_id_picks_its_monitor() {
        let ids = [69_733_382_u32, 1, 2];
        assert_eq!(display_index(ids, 2), Some(2));
        assert_eq!(display_index(ids, 69_733_382), Some(0));
        assert_eq!(display_index(ids, 3), None);
        assert_eq!(display_index([], 1), None);
    }
}
