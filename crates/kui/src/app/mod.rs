//! Application lifecycle and orchestration.
//!
//! This module provides the main application entry point and coordinates
//! the interaction between the winit event loop and the tokio async runtime.
//!
//! # Architecture Overview
//!
//! ```text
//! ┌────────────────────────────────────────────────────────────────────┐
//! │                              App                                   │
//! │                                                                    │
//! │   ┌──────────────┐    ┌─────────────────┐    ┌────────────────┐   │
//! │   │ AsyncRuntime │    │ GraphicsContext │    │ EventChannels  │   │
//! │   │   (tokio)    │    │     (wgpu)      │    │   (mpsc)       │   │
//! │   └──────────────┘    └─────────────────┘    └────────────────┘   │
//! │          │                    │                     │             │
//! │          │                    │                     │             │
//! │          ▼                    ▼                     ▼             │
//! │   ┌────────────────────────────────────────────────────────────┐  │
//! │   │                      AppHandler                            │  │
//! │   │              (winit ApplicationHandler)                    │  │
//! │   │                                                            │  │
//! │   │   - Window session store: tracks app-facing sessions       │  │
//! │   │   - Handles OS events                                      │  │
//! │   │   - Dispatches to async runtime                            │  │
//! │   │                                                            │  │
//! │   └────────────────────────────────────────────────────────────┘  │
//! │                              │                                    │
//! └──────────────────────────────┼────────────────────────────────────┘
//!                                │
//!                                ▼
//!                         winit::EventLoop
//!                        (blocks until exit)
//! ```
//!
//! # Startup Sequence
//!
//! 1. Create tokio async runtime, or take the app's (`App::with_tokio_handle`)
//! 2. Initialize wgpu graphics context (GPU selection, device creation)
//! 3. Create bidirectional event channels
//! 4. Spawn async event processor
//! 5. Create winit event loop and handler
//! 6. Create initial window sessions
//! 7. Enter event loop (blocks)
//!
//! # Example
//!
//! ```ignore
//! use kui::{
//!     App, Empty, WindowInstancePolicy, WindowKind, WindowOpenRequest, WindowOptions,
//! };
//!
//! fn main() {
//!     let main = WindowKind::new("main");
//!     App::new()
//!         .window_scene(main.clone(), WindowInstancePolicy::Singleton, |_session| Empty)
//!         .open_initial_window(WindowOpenRequest::new(
//!             main,
//!             WindowOptions::new("Main").size(1280, 720),
//!         ))
//!         .run();
//! }
//! ```

use kui_host::app::{clipboard, event_clock};
mod event_loop;
pub(crate) mod frame_mailbox;
mod frame_step;
#[cfg(feature = "testing")]
mod headless;
pub(crate) mod host_calls;
mod render_thread;
mod runtime;
#[cfg(feature = "testing")]
pub mod testing;
pub(crate) mod ui_thread;
pub(crate) use kui_host::app::vsync_select;
pub mod wake;
use kui_host::app::window_activity;
mod window_task;

pub use clipboard::{
    ClipboardError, ClipboardImage, ClipboardResult, ClipboardService, MemoryClipboardService,
    SystemClipboardService,
};
#[cfg(feature = "testing")]
pub use frame_step::{CaptureSink, FrameStep, FrameStepParts, StepOutcome};
pub(crate) use render_thread::FirstPresentHold;

use std::any::TypeId;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use winit::event_loop::EventLoop;

use crate::component::View;
use crate::event::create_control_channels;
use crate::graphics::GraphicsContext;
use crate::lifecycle::RuntimeContext;
use crate::window::{
    WindowController, WindowError, WindowInstancePolicy, WindowKind, WindowOpenRequest,
    WindowSceneDefinition, WindowSessionChangeHandler, WindowSessionContext,
    WindowSessionListSnapshot, shared_window_session_store,
};

pub use event_loop::EnvEntry;
use event_loop::{AppHandler, AppHandlerConfig, HostWake};
use runtime::AsyncRuntime;

/// Closure that resolves into an [`EnvEntry`] once the tokio runtime exists.
///
/// Held by [`App`] until [`App::run`] resolves them by calling each with the
/// freshly-built runtime context.
type RuntimeEnvFactory = Box<dyn FnOnce(&RuntimeContext) -> EnvEntry + Send>;

/// The main application builder and runner.
///
/// `App` provides a fluent builder API for configuring and launching
/// a kui application. It handles all initialization including GPU setup,
/// async runtime creation, and window management.
///
/// # Builder Pattern
///
/// The builder pattern registers reusable window scenes and declares sessions
/// to open before starting:
///
/// ```ignore
/// App::new()
///     .font(include_bytes!("fonts/Inter.ttf"))
///     .window_scene("main", WindowInstancePolicy::Singleton, |_session| Empty)
///     .open_initial_window(WindowOpenRequest::new("main", WindowOptions::new("Window 1")))
///     .run();
/// ```
///
/// # Lifecycle
///
/// When `run()` is called:
///
/// 1. **Tokio Runtime**: Created with default multi-threaded configuration,
///    or the app's own (see [`with_tokio_handle`](Self::with_tokio_handle))
/// 2. **GPU Initialization**: wgpu instance, adapter, and device are created
/// 3. **Font Loading**: Custom fonts are loaded into the shared text system
/// 4. **Channels**: Bidirectional event/command channels are established
/// 5. **Event Processor**: Async task spawned to handle events
/// 6. **Event Loop**: winit event loop starts and blocks
/// 7. **Windows**: Initial sessions are created on the first `resumed` event
///
/// The application runs until all windows are closed or an exit is requested.
///
/// # Thread Model
///
/// - **Main thread**: runs the winit event loop (required by the OS) and
///   routes OS events to each window's channel.
/// - **UI threads**: one per window, `kui-ui-<id>`, at user-interactive
///   QoS. Each runs its window's frame loop, parks on the window's wake
///   slot between iterations, and enters the tokio runtime so view code
///   can spawn onto it.
/// - **Render threads**: one per window; the GPU surface lives there.
/// - **Link threads**: the process display-link threads that tick every
///   window.
/// - **Tokio workers**: async business logic and I/O. With
///   [`with_tokio_handle`](Self::with_tokio_handle), the tokio workers are
///   the app's own.
/// - **Communication**: bounded channels whose sends wake their receiver
///   (a window channel signals the window's wake slot; host commands wake
///   the event loop).
pub struct App {
    /// Registered window scene factories by app-defined kind.
    window_scenes: FxHashMap<WindowKind, WindowSceneDefinition>,

    /// Initial window session requests to create when the application starts.
    initial_windows: Vec<WindowOpenRequest>,

    /// Font data to load at startup.
    ///
    /// Fonts are loaded into the shared TextSystem during initialization,
    /// before any windows are created. This ensures all windows share
    /// the same font resources.
    fonts: Vec<Vec<u8>>,

    /// Default font family for all text.
    ///
    /// If set, this font family is used for all text that doesn't
    /// explicitly specify a different font family.
    default_font_family: Option<String>,

    /// Pre-built environment entries that are inserted into every new
    /// window's root environment. Populated by [`App::env`].
    env_entries: Vec<EnvEntry>,

    /// Factories that need a tokio runtime handle to construct their value.
    /// Resolved during [`App::run`] right after the runtime is built and
    /// before any window is created.
    pending_runtime_env: Vec<RuntimeEnvFactory>,

    /// Optional app observer for durable window-session persistence.
    window_session_observer: Option<WindowSessionChangeHandler>,

    /// Optional clipboard backend installed on every new window's container.
    /// `None` keeps the container default (`MemoryClipboardService`).
    pub(crate) clipboard_override: Option<Arc<dyn ClipboardService>>,

    /// User shader registry. Sealed at [`App::run`] and shared with
    /// every window's renderer.
    shader_registry: crate::render::ShaderRegistry,

    /// The app's own tokio runtime, from [`App::with_tokio_handle`]. `None`
    /// makes [`App::run`] build and stop a runtime of its own.
    tokio_handle: Option<tokio::runtime::Handle>,
}

impl App {
    /// Creates a new application builder with no registered window scenes.
    ///
    /// At least one window scene should be registered and opened with
    /// [`open_initial_window()`](Self::open_initial_window) before calling
    /// [`run()`](Self::run), otherwise the application will start with no
    /// visible UI.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let app = App::new();
    /// ```
    pub fn new() -> Self {
        // The startup timeline's origin: the earliest point KUI runs.
        crate::metrics::startup::StartupTimeline::global()
            .stamp(crate::metrics::startup::StartupStage::ProcessStart);
        Self {
            window_scenes: FxHashMap::default(),
            initial_windows: Vec::new(),
            fonts: Vec::new(),
            default_font_family: None,
            env_entries: Vec::new(),
            pending_runtime_env: Vec::new(),
            window_session_observer: None,
            clipboard_override: None,
            shader_registry: crate::render::ShaderRegistry::new(),
            tokio_handle: None,
        }
    }

    /// Register a user WGSL shader with the application's shader
    /// registry. Returns a [`ShaderId`](crate::render::ShaderId) usable
    /// in `Primitive::Shader` or `GroupEffect::Shader`.
    ///
    /// Shaders registered here are built into render pipelines by the
    /// device's pipeline set, which [`App::run`] starts on the guessed
    /// surface format before any window exists; a window whose surface
    /// format differs builds that format when it opens. Registration after
    /// [`App::run`] is not supported.
    ///
    /// # Panics
    ///
    /// Panics if the schema is misaligned (see
    /// [`ShaderLayout::from_schema`](crate::render::ShaderLayout::from_schema)).
    pub fn register_shader(
        &mut self,
        name: &'static str,
        source: crate::render::ShaderSource,
        schema: crate::render::ShaderSchema,
    ) -> crate::render::ShaderId {
        self.shader_registry.register(name, source, schema)
    }

    /// Read-only access to the shader registry. Intended for tests and
    /// internal renderer wiring.
    #[must_use]
    pub fn shader_registry(&self) -> &crate::render::ShaderRegistry {
        &self.shader_registry
    }

    /// Insert a value into every new window's root environment, keyed by its
    /// [`TypeId`]. Acts like SwiftUI's `.environment(_:)` modifier at the
    /// app level.
    ///
    /// `value` must be `Send + Sync + 'static`. If multiple values share the
    /// same type, the last one wins.
    #[must_use]
    pub fn env<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.env_entries.push(EnvEntry {
            type_id: TypeId::of::<T>(),
            value: Arc::new(value),
        });
        self
    }

    /// Like [`Self::env`] but the value is constructed by a closure that
    /// receives a handle to the tokio runtime. Useful for installing
    /// services that must be built against a real `tokio::runtime::Handle`
    /// (an HTTP client, a notification service, etc.) without
    /// forcing the caller to drive `App::run` from inside an async context.
    ///
    /// The closure runs once during [`Self::run`] right after the runtime
    /// is created and before any window is opened.
    #[must_use]
    pub fn env_with_runtime<T, F>(mut self, factory: F) -> Self
    where
        T: Send + Sync + 'static,
        F: FnOnce(&tokio::runtime::Handle) -> T + Send + 'static,
    {
        self.pending_runtime_env
            .push(Box::new(move |runtime: &RuntimeContext| {
                let value = factory(runtime.handle());
                EnvEntry {
                    type_id: TypeId::of::<T>(),
                    value: Arc::new(value),
                }
            }));
        self
    }

    /// Like [`Self::env_with_runtime`] but receives KUI's full runtime
    /// context, including the app-shutdown token and supervised task group.
    ///
    /// Use this for long-lived services such as WebSocket, MQTT, or gRPC
    /// clients that should share KUI's tokio runtime, spawn named service
    /// tasks, and close gracefully when the app exits.
    #[must_use]
    pub fn env_with_runtime_context<T, F>(mut self, factory: F) -> Self
    where
        T: Send + Sync + 'static,
        F: FnOnce(&RuntimeContext) -> T + Send + 'static,
    {
        self.pending_runtime_env
            .push(Box::new(move |runtime: &RuntimeContext| {
                let value = factory(runtime);
                EnvEntry {
                    type_id: TypeId::of::<T>(),
                    value: Arc::new(value),
                }
            }));
        self
    }

    /// Sets the default font family for all text in the application.
    ///
    /// This font family is used for all text that doesn't explicitly
    /// specify a different font family via `TextView::font_family()`.
    ///
    /// # Arguments
    ///
    /// * `family` - The font family name (e.g., "JetBrainsMono Nerd Font")
    ///
    /// # Example
    ///
    /// ```ignore
    /// App::new()
    ///     .default_font("JetBrainsMono Nerd Font")
    ///     // Register scenes and open initial sessions before run().
    ///     .run();
    /// ```
    pub fn default_font(mut self, family: impl Into<String>) -> Self {
        self.default_font_family = Some(family.into());
        self
    }

    /// Adds a font to be loaded at application startup.
    ///
    /// Fonts are loaded into a shared text system that is used by all windows.
    /// This ensures consistent text rendering across the application and
    /// avoids redundant font loading.
    ///
    /// # Arguments
    ///
    /// * `data` - The font file data (TTF or OTF format)
    ///
    /// # Returns
    ///
    /// Self for method chaining.
    ///
    /// # Example
    ///
    /// ```ignore
    /// App::new()
    ///     .font(include_bytes!("../assets/fonts/Inter-Regular.ttf"))
    ///     .font(include_bytes!("../assets/fonts/Inter-Bold.ttf"))
    ///     // Register scenes and open initial sessions before run().
    ///     .run();
    /// ```
    ///
    /// # Note
    ///
    /// System fonts are automatically loaded. Custom fonts added here
    /// supplement the system fonts and can be selected via font family
    /// name in text styles.
    pub fn font(mut self, data: &[u8]) -> Self {
        self.fonts.push(data.to_vec());
        self
    }

    /// Register a reusable window scene kind.
    ///
    /// The factory is called once for each opened window session of this kind.
    /// It receives app-facing [`WindowSessionContext`]. Dynamic view-local
    /// descriptions belong in retained [`crate::reactive::Reactive`] scopes.
    #[must_use]
    pub fn window_scene<V, F>(
        mut self,
        kind: impl Into<WindowKind>,
        policy: WindowInstancePolicy,
        factory: F,
    ) -> Self
    where
        V: View,
        F: Fn(WindowSessionContext) -> V + Send + Sync + 'static,
    {
        let kind = kind.into();
        assert!(
            !self.window_scenes.contains_key(&kind),
            "window scene kind `{kind}` is already registered"
        );
        self.window_scenes
            .insert(kind, WindowSceneDefinition::new(policy, factory));
        self
    }

    /// Adds an initial window session to open when the application starts.
    ///
    /// Multiple sessions can be added by chaining calls. The request kind must
    /// be registered with [`Self::window_scene`] before the app is run.
    #[must_use]
    pub fn open_initial_window(mut self, request: WindowOpenRequest) -> Self {
        self.initial_windows.push(request);
        self
    }

    /// Register a callback invoked whenever the open window-session snapshot changes.
    #[must_use]
    pub fn on_window_sessions_changed<F>(mut self, observer: F) -> Self
    where
        F: Fn(WindowSessionListSnapshot) + Send + Sync + 'static,
    {
        self.window_session_observer = Some(Arc::new(observer));
        self
    }

    /// Install a clipboard backend (typically `SystemClipboardService`) on
    /// every window. Without this, windows use the in-memory default.
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: Arc<dyn ClipboardService>) -> Self {
        self.clipboard_override = Some(clipboard);
        self
    }

    /// Run KUI on the app's own tokio runtime instead of a runtime of its
    /// own (I-26). The handle must be a multi-thread runtime's, typically
    /// from `#[tokio::main]`:
    ///
    /// ```no_run
    /// # use kui::App;
    /// #[tokio::main]
    /// async fn main() {
    ///     App::new()
    ///         .with_tokio_handle(tokio::runtime::Handle::current())
    ///         // scenes, initial windows ...
    ///         .run();
    /// }
    /// ```
    ///
    /// The runtime needs its time driver, which `#[tokio::main]` turns on (a
    /// `Builder` turns it on with `enable_all`): KUI's exit waits on a tokio
    /// timer. At exit KUI drains its own supervised tasks; the runtime keeps
    /// running.
    #[must_use]
    pub fn with_tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Restore window sessions from a serializable snapshot.
    ///
    /// KUI recreates only registered window kinds; apps decide where snapshots
    /// are persisted and how to handle stale records.
    pub fn restore_window_sessions(
        mut self,
        snapshot: WindowSessionListSnapshot,
    ) -> Result<Self, WindowError> {
        for session in &snapshot.sessions {
            if !self.window_scenes.contains_key(&session.kind) {
                return Err(WindowError::UnknownKind(session.kind.clone()));
            }
        }
        self.initial_windows.extend(
            snapshot
                .sessions
                .iter()
                .map(WindowOpenRequest::from_snapshot),
        );
        Ok(self)
    }

    /// Runs the application, blocking until all windows are closed.
    ///
    /// This method:
    /// 1. Initializes all subsystems (tokio, wgpu, channels)
    /// 2. Creates the configured initial window sessions
    /// 3. Enters the event loop
    /// 4. Returns when all windows are closed
    ///
    /// # Blocking
    ///
    /// This method blocks the current thread for the lifetime of the
    /// application. It should typically be the last call in `main()`.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - Tokio runtime creation fails
    /// - it is called inside a tokio runtime without
    ///   [`with_tokio_handle`](Self::with_tokio_handle) ("App::run was called
    ///   inside a tokio runtime; pass it with
    ///   App::with_tokio_handle(tokio::runtime::Handle::current())")
    /// - the handle given to `with_tokio_handle` is a current-thread
    ///   runtime's ("App::with_tokio_handle needs a multi-thread runtime's
    ///   handle")
    /// - it is called inside a tokio runtime other than the one whose handle
    ///   was given ("App::run runs inside a different tokio runtime than the
    ///   handle given to App::with_tokio_handle")
    /// - GPU adapter is not found
    /// - GPU device creation fails
    /// - Event loop creation fails
    ///
    /// # Example
    ///
    /// ```ignore
    /// fn main() {
    ///     // Setup code...
    ///     
    ///     // Register scenes and open initial sessions before run().
    ///     
    ///     // This code runs after all windows are closed
    ///     println!("Application closed");
    /// }
    /// ```
    pub fn run(mut self) {
        // The runtime comes first: startup blocks on it (GPU, fonts).
        let async_runtime = AsyncRuntime::for_app(self.tokio_handle.take());
        if async_runtime.is_borrowed() {
            // On the app's `#[tokio::main]` thread its runtime is entered,
            // where any `block_on` panics. `block_in_place` leaves that state
            // for the app's life; `for_app` checked the runtime is
            // multi-thread, where that is allowed.
            tokio::task::block_in_place(move || self.run_on(async_runtime));
        } else {
            self.run_on(async_runtime);
        }
    }

    /// The app's whole life on `async_runtime`: startup, the event loop, and
    /// the exit that joins every UI thread and drains KUI's tasks.
    fn run_on(mut self, async_runtime: AsyncRuntime) {
        // Initialize GPU and load fonts (blocks until complete). The
        // registry is sealed here: the device's pipeline set builds one
        // pipeline per registered shader and format.
        let graphics = async_runtime.block_on(GraphicsContext::new(
            self.fonts,
            self.default_font_family,
            Arc::new(self.shader_registry),
        ));

        // The host wakes on proxy user events (H01), so the event loop exists
        // before the command channel that wakes it.
        let event_loop = EventLoop::<HostWake>::with_user_event()
            .build()
            .expect("Failed to create event loop");
        // One proxy serves every wake: the command latch, the OS activity
        // observers and the windows' death notices. Each winit proxy, clones
        // included, adds a run-loop source to the main run loop that is
        // never removed.
        let proxy = Arc::new(event_loop.create_proxy());

        // Create control plane channels (app-level events and commands)
        // Per-window channels are created when each window is created
        let (control_tx, control_rx) = create_control_channels(proxy.clone());

        // Low Power and Reduce Motion (V1-D17): observe, then read once. An
        // observer only wakes the host, which reads the flags on this thread
        // and fans out a change (`AppHandler::broadcast_os_activity`).
        let os_activity = Arc::new(crate::platform::OsActivityCell::default());
        let _os_activity_observers = {
            let proxy = Arc::clone(&proxy);
            crate::platform::observe_os_activity(
                &os_activity,
                Arc::new(move || {
                    let _ = proxy.send_event(HostWake::OsActivity);
                }),
            )
        };
        let session_store = shared_window_session_store();
        let window_controller =
            WindowController::new(control_tx.command_tx.clone(), session_store.clone());

        // Resolve any pending runtime-dependent env entries now that the
        // tokio runtime exists. This is the seam apps use to construct a
        // runtime-bound service before windows are created.
        let runtime_context = async_runtime.context();
        for factory in self.pending_runtime_env.drain(..) {
            self.env_entries.push(factory(&runtime_context));
        }
        self.env_entries.push(EnvEntry {
            type_id: TypeId::of::<WindowController>(),
            value: Arc::new(window_controller.clone()),
        });
        let env_entries = Arc::new(self.env_entries);

        // Spawn async control task in tokio runtime
        // This task will spawn per-window tasks as windows are created
        async_runtime.spawn(control_rx);

        // Wait mode: only wake on events (power efficient)
        event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);

        // Create handler with initial window session requests
        let mut handler = AppHandler::new(AppHandlerConfig {
            graphics,
            channels: control_tx,
            runtime_context,
            window_scenes: self.window_scenes,
            initial_windows: self.initial_windows,
            session_store,
            window_controller,
            env_entries,
            session_observer: self.window_session_observer,
            clipboard_override: self.clipboard_override,
            os_activity,
            proxy: Arc::clone(&proxy),
        });

        // Enter event loop (blocks until exit)
        event_loop.run_app(&mut handler).expect("Event loop error");

        // End every window's loop and join its UI thread, of open windows
        // and of windows still closing, while the handler still holds each
        // window's `Arc<Window>` (D4): winit's macOS `Window` drop waits on
        // the main thread, which runs no event loop now, so a UI thread
        // must not drop the last one. A loop that has not ended within
        // 250 ms in all is detached.
        handler.shutdown_ui_threads();

        // Drop the handler first so windows, event senders, and app environment
        // handles are released before runtime task draining begins.
        drop(handler);

        // Tell runtime-linked services to close after UI resources are gone.
        async_runtime.request_shutdown();

        // Explicitly shut down the runtime, waiting for all tasks to complete
        async_runtime.shutdown();
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::component::primitives::Empty;
    use crate::window::{
        LatencyProfile, WindowInstancePolicy, WindowKind, WindowOptions, WindowPresentation,
        WindowSessionId, WindowSessionListSnapshot, WindowSessionSnapshot,
    };

    use super::*;

    #[test]
    fn restore_window_sessions_reports_missing_registered_kind() {
        let snapshot = WindowSessionListSnapshot {
            sessions: vec![WindowSessionSnapshot {
                id: WindowSessionId::next(),
                kind: WindowKind::new("missing"),
                title: "Missing".to_string(),
                width: 320,
                height: 240,
                position: None,
                monitor: None,
                presentation: WindowPresentation::Windowed,
                resizable: true,
                latency_profile: LatencyProfile::Balanced,
                payload: None,
                focused: false,
                active_scene_id: None,
            }],
        };

        let error = match App::new().restore_window_sessions(snapshot) {
            Ok(_) => panic!("restore should reject unknown window kinds"),
            Err(error) => error,
        };

        assert_eq!(error, WindowError::UnknownKind(WindowKind::new("missing")));
    }

    #[test]
    fn restore_window_sessions_recreates_registered_requests() {
        let id = WindowSessionId::next();
        let app =
            App::new().window_scene("workspace", WindowInstancePolicy::Singleton, |_session| {
                Empty
            });
        let snapshot = WindowSessionListSnapshot {
            sessions: vec![WindowSessionSnapshot {
                id,
                kind: WindowKind::new("workspace"),
                title: "Workspace".to_string(),
                width: 1280,
                height: 720,
                position: Some(crate::window::WindowPosition::new(50, 60)),
                monitor: None,
                presentation: WindowPresentation::Maximized,
                resizable: false,
                latency_profile: LatencyProfile::LowLatency,
                payload: Some(serde_json::json!({ "layout": "charts" })),
                focused: true,
                active_scene_id: None,
            }],
        };

        let app = app.restore_window_sessions(snapshot).unwrap();
        let request = app
            .initial_windows
            .first()
            .expect("restore should add an initial open request");

        assert_eq!(request.kind(), &WindowKind::new("workspace"));
        assert_eq!(request.options().title, "Workspace");
        assert_eq!(request.options().width, 1280);
        assert_eq!(request.options().height, 720);
        assert!(!request.options().resizable);
        assert_eq!(
            request.options().latency_profile,
            LatencyProfile::LowLatency
        );
        assert_eq!(
            request.options().presentation,
            WindowPresentation::Maximized
        );
        assert!(request.options().focus_on_open);
        assert_eq!(
            request.payload_json_value(),
            Some(&serde_json::json!({ "layout": "charts" }))
        );
    }

    #[test]
    fn on_window_sessions_changed_installs_observer() {
        let app = App::new().on_window_sessions_changed(|_| {});

        assert!(app.window_session_observer.is_some());
    }

    #[test]
    #[should_panic(expected = "window scene kind `main` is already registered")]
    fn duplicate_window_scene_registration_panics() {
        let _ = App::new()
            .window_scene("main", WindowInstancePolicy::Singleton, |_session| Empty)
            .window_scene("main", WindowInstancePolicy::Multiple, |_session| Empty);
    }

    #[test]
    fn open_initial_window_records_request_without_old_window_settings() {
        let request = WindowOpenRequest::new("main", WindowOptions::new("Main").size(1024, 768));

        let app = App::new().open_initial_window(request);

        assert_eq!(app.initial_windows.len(), 1);
        assert_eq!(app.initial_windows[0].kind(), &WindowKind::new("main"));
    }

    #[test]
    fn with_clipboard_stores_the_override() {
        use crate::app::MemoryClipboardService;
        let app = App::new().with_clipboard(MemoryClipboardService::shared());
        assert!(app.clipboard_override.is_some());
    }
}
