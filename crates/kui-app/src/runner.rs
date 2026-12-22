//! A kui-core window on screen. winit's event loop runs on the main
//! thread, and kui-host's window loop drives the window's [`CoreWindow`] on
//! the window's own UI thread.
//!
//! [`run`] opens one window and returns when it closes. It runs on macOS
//! only for now: the loop builds no frame until the window server reports
//! the window visible, and winit does not report that on every platform.
//! - **Main thread** (winit). It makes the device and the hidden window,
//!   then the window's surface (kui-host's [`WindowSurface`], whose Metal
//!   layer reports each drawable's presented time), its event channel, its
//!   vsync source on the process's link thread, and the display the loop's
//!   pacer follows. It spawns the UI thread, then shows the window. From
//!   then on, each winit event becomes a host event and goes down the
//!   channel:
//!   - input goes through kui-host's [`InputTranslator`], which stamps each
//!     event with the host's [`EventClock`] while the OS event is still
//!     current, and reads a scroll's phases from it;
//!   - the window's occlusion, size, scale, display and full-screen state
//!     go as they are.
//! - **UI thread** (`kui-ui-<id>`, user-interactive QoS). kui-host's
//!   [`WindowLoop`] paces every frame to the window's display. The
//!   window's [`CoreWindow`] dispatches the waiting input at each frame's
//!   produce point, runs the phases and draws into its retained target,
//!   and the encode composites that target onto the drawable.
//! - **Host calls.** The window writes a changed cursor or background
//!   into its [`HostCallCell`], which wakes the main thread without
//!   waiting for it: through the text view's wake source, which allocates
//!   nothing, or the event loop's proxy for a window with no text view.
//!   The main thread makes the owed calls on its window at the start of
//!   each turn, before each window event, and at the wake. Whether the
//!   focus takes text (the IME mode) is no host call: it rides in the text
//!   client's snapshot.
//! - **Text** (macOS). kui-host's [`TextView`] covers winit's view and,
//!   while the focus takes text, routes each key through AppKit's text
//!   system. The text, compositions and commands it produces go down the
//!   channel from its callbacks, stamped by the same clock as the
//!   translator's input; a key it turned into commands reaches the
//!   translator through winit with the view's note.
//! - **A full channel.** Only a pointer move, which the next one
//!   supersedes, is ever dropped: any other event the channel refuses (a
//!   text input, a key, a button, a Tab) waits in the window's [`Outbox`],
//!   every later event queues behind it so none overtakes it, and the main
//!   thread sends them on at each turn, waking again after [`OUTBOX_RETRY`]
//!   until none is left.
//! - **The menu bar** (macOS). winit's own menu is off: at the first
//!   resume the main thread builds kui-host's [`MenuBar`] from the
//!   window's [`Config::menu_bar`], a bar checked when it was made, and
//!   keeps it until the run ends. The key window's text view answers the
//!   Edit menu's items and the app's own items: each sends its command
//!   down the window's key route ([`kui_core::input::Event::Command`]), an
//!   app's item once per press. An app's item whose chord a field keeps
//!   (Command with Delete, Return or an arrow) takes no typed key while a
//!   field has the focus and leaves the chord to it as a key (kui-host's
//!   `window::text_view` and `tests/menu_view.rs`). Cut and Copy show
//!   greyed in a password field and in a field with no selection, yet the
//!   view still takes their typed chords (a password field's beep). The
//!   window's enabled and checked bits for the app's items
//!   ([`kui_core::phase::Lease::set_command_enabled`]) reach the view
//!   through the window's host calls at the end of the UI-thread step that
//!   wrote them, a covered window's too, and the menu reads them as it
//!   opens and as it matches a chord.
//! - **App events** (macOS). The process executor's app event route
//!   (kui-host's `app_events`) takes the GetURL and open-documents Apple
//!   Events from directly before the event loop runs: a link with one of
//!   the app's URL schemes, or files to open. What arrives before the
//!   window's setup has run waits; once it has, and before its UI thread
//!   starts, the waiting events go down the window's channel as
//!   `WindowEvent::App`, and later ones at the executor's passes, so the
//!   UI thread runs the window's handlers ([`SetupCx::on_app_event`]) in
//!   order with its input. A full channel keeps them in the outbox. With no
//!   handler, and once the run is ending, they are dropped.
//! - **Close and quit.** The close button, the app menu's Quit (⌘Q), the
//!   OS's quit request (the Dock's Quit, the app switcher's ⌘Q, a logout,
//!   a restart or a shutdown: kui-host's [`QuitRequests`]) and a first
//!   `SIGINT` or `SIGTERM` (kui-host's [`SignalQuit`]; the rules for a
//!   second one, and for one during the exit, are [`run_scoped`]'s) each
//!   ask the loop to end and hide the window, once, and record why
//!   ([`ExitReason`]: a death wins, then AppKit's `terminate:` or a window
//!   that did not open, then the system's quit, then the first of the
//!   rest). The UI thread runs the window's close handlers
//!   ([`SetupCx::on_close`]) as its loop ends. The main thread waits for
//!   the UI thread to end, for at most [`UI_THREAD_EXIT_TIMEOUT`] after
//!   the close, then drops the window and exits the event loop. The UI
//!   thread's surface holds the window too, so the main thread's reference
//!   is the last only once that thread has ended: winit closes a window on
//!   the main thread and waits for it there (D4,
//!   [`kui_host::app::ui_thread`]). A UI thread still running at the
//!   timeout is detached, and the main thread keeps its reference for good,
//!   so the window is never dropped elsewhere. As the event loop exits
//!   (and inside AppKit's `terminate:`, which code outside KUI may call),
//!   the main thread's host queue stops, the app's exit hook runs
//!   ([`run_scoped`]), and then the host worker serves what it has queued
//!   and stops, within what is left of the same bound (the exit's one
//!   budget; the hook's own time is not counted), and never less than
//!   [`WORKER_DRAIN_FLOOR`], which only an exit with worker work left
//!   waits out ([`drain_budget`]). [`run`] then
//!   returns `Ok(())`, on every one of these paths, so the app can save
//!   before it exits. A panic on the UI thread closes the window, and
//!   [`run`] returns [`RunError::Died`].
//!
//! **Costs**, all on the main thread and none on the frame path:
//! - per OS input event, the translator's stamp (a clock read and the
//!   current event's time), one channel send (a lock) and one wake of the
//!   UI thread; a wheel event also reads the current event's two phases,
//!   and is up to three sends;
//! - per move of the window, per un-occlusion and per scale change, a read
//!   of its display;
//! - per app event, a send (the executor's pass);
//! - per main-thread wake while the window is full screen, and per resize,
//!   one read of winit's full-screen state;
//! - per turn and per window event, one atomic load for the host calls,
//!   and per changed cursor or background a lock and the call itself;
//!   with events waiting in the outbox, a send each;
//! - the text view's costs (kui-host's `window::text_view`): per pointer
//!   event one forward, per primary press one retain (the kept
//!   mouse-down a window drag needs), and per key with the focus on text
//!   one `handleEvent:` and a send per text callback.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use kui_core::phase::{Body, Config};
use kui_frame::GpuPrewarm;
use kui_frame::link_thread::{LinkHandle, LinkThread};
use kui_host::app::app_events::AppEventSink;
use kui_host::app::background::{ActiveWatch, BackgroundWatch, app_active};
use kui_host::app::clipboard::{ClipboardService, SystemClipboardService};
use kui_host::app::event_clock::{EventClock, OsInputKind};
use kui_host::app::host_calls::{
    HostCallCell, HostCallSink, HostCallTarget, JobRoute, ProcessActivity, WindowCalls,
    make_owed_host_calls, read_clipboard,
};
#[cfg(target_os = "macos")]
use kui_host::app::host_seam::MainWindow;
use kui_host::app::host_seam::ProcessExecutor;
use kui_host::app::ime_slot::{ImeWake, ime_slot};
#[cfg(target_os = "macos")]
use kui_host::app::locale_os::{ClockSetObserver, OsReads};
use kui_host::app::locale_route::{LocaleKinds, LocaleRoute, StartTake};
use kui_host::app::menu::{CommandWords, MenuBar};
use kui_host::app::menu_titles::MenuTitles;
use kui_host::app::quit::{QuitKind, QuitRequests};
use kui_host::app::signals::SignalQuit;
use kui_host::app::translate::{InputTranslator, Translated};
use kui_host::app::ui_thread::{UI_THREAD_EXIT_TIMEOUT, UiThread, UiThreadExit, UiThreadHandle};
use kui_host::app::vsync_select::window_vsync_source;
use kui_host::app::wake::WakeSlot;
use kui_host::app::window_loop::{Present, UiCore, WindowLoop, WindowLoopParts};
use kui_host::event::{
    QueueWaker, TrySendError, WindowEvent as HostEvent, WindowEventTx, WindowGeometry,
    create_window_channel,
};
use kui_host::graphics::prewarm::WindowPrewarm;
use kui_host::graphics::{DeviceAccess, SurfaceOptions, WindowSurface};
use kui_host::input::{InputEvent, KeyTime, TextEntry, TextFrom, TextInputEvent};
use kui_host::window::WindowId as HostWindowId;
use kui_host::window::display_info::{DisplayInfo, DisplayTarget, WindowDisplay};
use kui_host::window::text_view::{TextHost, TextView, TextViewRef};
use kui_host::window::{
    InputPreferences, ScrollTrackJumpsObserver, SystemAppearance, SystemColorScheme,
    SystemPreferencesObserver, WindowPresentation, system_low_power, system_reduce_motion,
};
use kui_locale::LocaleFacts;
use kui_render::{
    DeviceOptions, DeviceShared, NoAdapter, RetainedTarget, UploadRoute, WindowConfig,
};
use kui_types::{Color, Command, ImeSnapshot, Size};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow as WinitFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowAttributes, WindowId};

use crate::drawing::{Drawing, clear_colour};
use crate::glyphs::{self, GlyphWorker};
use crate::scope::{ExitCx, ExitReason, LaunchCx};
use crate::session::{OpenPlacement, RunSession, SessionOptions};
use crate::window::{CoreWindow, Restored, SetupCx, Viewport, renderer_config};

/// What [`run`] opens.
#[derive(Debug, Clone)]
pub struct WindowOptions {
    /// The window's title.
    pub title: String,
    /// The content's size, in points. The window opens at it clamped into
    /// `min_size` and `max_size`.
    pub size: Size,
    /// The smallest content size the user can resize the window to, in
    /// points, or `None` for AppKit's own. A side may be `0.0`; one that is
    /// negative, infinite or NaN fails [`run`] ([`RunError::SizeLimits`]).
    /// AppKit keeps it in points, so a move to a display of another scale
    /// keeps it. It binds the user's resizes: a window that is not
    /// `resizable` only opens at its size raised to it, and the root still
    /// lays out at whatever size AppKit gives (a display smaller than the
    /// minimum gives less).
    pub min_size: Option<Size>,
    /// The largest content size the user can resize the window to, in
    /// points, or `None` for no limit. An infinite side leaves that axis
    /// unbounded; one that is negative or NaN, or below `min_size`'s, fails
    /// [`run`] ([`RunError::SizeLimits`]). Kept in points, as `min_size`.
    pub max_size: Option<Size>,
    /// Whether the user can resize the window (off by default). A
    /// `CoreWindow`'s retained target follows each resize (F-170).
    pub resizable: bool,
    /// The phases' settings, the menu bar among them
    /// ([`Config::menu_bar`]), which is the process's.
    pub config: Config,
    /// The renderer's capacities, raised to hold `config`'s window: a
    /// segment a node, and a row each of its rows and origin rows
    /// ([`crate::renderer_config`]). The renderer's clear colour is
    /// `background`'s and its scale the window's, so neither is a field.
    pub capacity: RendererCapacity,
    /// The colour the layer shows before the first frame and beside the
    /// last frame during a live resize, the renderer's clear colour, and
    /// what the composite shows where the retained target does not reach:
    /// one colour for all three when it is opaque. A translucent one is not
    /// the same on the layer (straight alpha) and the opaque drawable (the
    /// premultiplied colour): KUI's windows are opaque.
    pub background: Color,
    /// The palette slot the background follows (`F-350`), or `None` to
    /// keep `background` for the window's life. A frame that writes the
    /// slot sets the renderer's clear colour and the window's and its
    /// layer's backgrounds to the entry, which must be opaque. A theme's
    /// background is its ambient `Bg` slot, which `kui::App` binds.
    pub clear_slot: Option<u16>,
    /// Whether the process stays out of App Nap while it runs, and how
    /// far: [`ProcessActivity::Off`] by default. The value is the
    /// process's; the newest write wins. Stored only: the host acts on it
    /// from MT-26b.
    pub process_activity: ProcessActivity,
    /// Whether the host may wake the GPU just before each frame the
    /// window's pacer plans, so the frame's GPU work starts at once
    /// (F-841): [`GpuPrewarm::Off`] by default, which wakes nothing and
    /// plans every frame with the GPU's late start in it. Read when the
    /// window opens; it has an effect only where the GPU is driven through
    /// Metal.
    pub gpu_prewarm: GpuPrewarm,
    /// The window's session (design 1.12 §3.7): `Some` opens it where it
    /// was last, and records where it goes, in `session.json` in KUI's own
    /// subfolder of the app's data folder; `None` (the default) opens it at
    /// its default placement and records nothing. It needs kui-app's
    /// `session` feature on macOS (else the run warns once and opens at the
    /// default placement), and `KUI_SESSION=off` turns it off for a run.
    /// A second instance of the app opens at the default placement.
    pub session: Option<SessionOptions>,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            title: "kui".to_owned(),
            size: Size::new(800.0, 600.0),
            min_size: None,
            max_size: None,
            resizable: false,
            config: Config::default(),
            capacity: RendererCapacity::default(),
            background: Color::rgb(0, 0, 0),
            clear_slot: None,
            process_activity: ProcessActivity::Off,
            gpu_prewarm: GpuPrewarm::default(),
            session: None,
        }
    }
}

/// The renderer's capacities a window opens with ([`WindowOptions::capacity`]).
///
/// They are kui-render's [`WindowConfig`] without its clear colour and
/// clear slot, which the window's background and clear slot set, its
/// scale, which the window's display
/// sets, and its first-use wait, which keeps kui-render's default. The
/// fields are [`WindowConfig`]'s, documented there; the default is
/// kui-render's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RendererCapacity {
    /// Quad records the quad slab retains at first.
    pub max_quads: u32,
    /// Line records the line slab retains at first.
    pub max_lines: u32,
    /// Glyph records the glyph slab retains at first.
    pub max_glyphs: u32,
    /// Records of each kind its transient region holds.
    pub transient_records: u32,
    /// Bytes of retained blocks the window may hold across kinds.
    pub budget_bytes: u64,
    /// Resolved rows.
    pub max_rows: u32,
    /// Segment indices the store reserves for.
    pub max_segments: u32,
    /// Runs the store reserves for.
    pub max_runs: u32,
    /// Freed blocks each kind can hold while a staged frame waits.
    pub max_pending_frees: u32,
    /// Bytes in each of the staging ring's three regions.
    pub staging_region_bytes: u64,
    /// Frames of pass timestamps kept; 0 turns them off.
    pub gpu_timing_frames: u32,
}

impl Default for RendererCapacity {
    fn default() -> Self {
        // Named whole, so a field kui-render adds is a choice made here.
        let WindowConfig {
            max_quads,
            max_lines,
            max_glyphs,
            transient_records,
            budget_bytes,
            max_rows,
            max_segments,
            max_runs,
            max_pending_frees,
            staging_region_bytes,
            clear: _,
            clear_slot: _,
            gpu_timing_frames,
            scale: _,
            first_use_wait: _,
        } = WindowConfig::default();
        Self {
            max_quads,
            max_lines,
            max_glyphs,
            transient_records,
            budget_bytes,
            max_rows,
            max_segments,
            max_runs,
            max_pending_frees,
            staging_region_bytes,
            gpu_timing_frames,
        }
    }
}

impl RendererCapacity {
    /// kui-render's config of these capacities, clearing to `clear`, at
    /// kui-render's default scale and first-use wait (a window's drawing
    /// sets its scale from its viewport).
    fn window_config(self, clear: wgpu::Color) -> WindowConfig {
        let Self {
            max_quads,
            max_lines,
            max_glyphs,
            transient_records,
            budget_bytes,
            max_rows,
            max_segments,
            max_runs,
            max_pending_frees,
            staging_region_bytes,
            gpu_timing_frames,
        } = self;
        WindowConfig {
            max_quads,
            max_lines,
            max_glyphs,
            transient_records,
            budget_bytes,
            max_rows,
            max_segments,
            max_runs,
            max_pending_frees,
            staging_region_bytes,
            clear,
            gpu_timing_frames,
            ..WindowConfig::default()
        }
    }
}

/// Why [`run`] failed. Each variant with a cause keeps it as its
/// [`std::error::Error::source`].
#[derive(Debug)]
#[non_exhaustive]
pub enum RunError {
    /// The machine has no GPU device for the window.
    NoAdapter(NoAdapter),
    /// winit made no event loop, or its loop failed: winit's error.
    EventLoop(Box<dyn std::error::Error + Send + Sync>),
    /// The window, its surface or its UI thread could not be made.
    Open(OpenError),
    /// The window's UI thread panicked, and the window closed.
    Died,
    /// The options' size limits cannot hold
    /// ([`WindowOptions::min_size`], [`WindowOptions::max_size`]): a side
    /// is negative or NaN, the minimum's is infinite, or the minimum is
    /// above the maximum on an axis. `run` checks them before it makes a
    /// device or a window.
    #[non_exhaustive]
    SizeLimits {
        /// The options' minimum.
        min: Option<Size>,
        /// The options' maximum.
        max: Option<Size>,
    },
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAdapter(error) => write!(f, "no GPU device: {error}"),
            Self::EventLoop(error) => write!(f, "the event loop failed: {error}"),
            Self::Open(error) => write!(f, "the window did not open: {error}"),
            Self::Died => f.write_str("the window's UI thread panicked"),
            Self::SizeLimits { min, max } => write!(
                f,
                "the window's size limits cannot hold: minimum {}, maximum {}",
                Limit(*min),
                Limit(*max)
            ),
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoAdapter(error) => Some(error),
            Self::EventLoop(error) => Some(&**error),
            Self::Open(error) => Some(error),
            Self::Died | Self::SizeLimits { .. } => None,
        }
    }
}

/// A size limit in a message: `width x height` points, or `none`.
struct Limit(Option<Size>);

impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(Size { width, height }) => write!(f, "{width} x {height}"),
            None => f.write_str("none"),
        }
    }
}

/// What [`RunError::Open`] could not make. Each variant keeps its cause
/// as its [`std::error::Error::source`].
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenError {
    /// winit made no window: winit's error.
    Window(Box<dyn std::error::Error + Send + Sync>),
    /// The window has no surface to present to: kui-host's error.
    Surface(Box<dyn std::error::Error + Send + Sync>),
    /// The window's UI thread did not start.
    UiThread(std::io::Error),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Window(error) => write!(f, "no window: {error}"),
            Self::Surface(error) => write!(f, "no surface: {error}"),
            Self::UiThread(error) => write!(f, "no UI thread: {error}"),
        }
    }
}

impl std::error::Error for OpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Window(error) | Self::Surface(error) => Some(&**error),
            Self::UiThread(error) => Some(error),
        }
    }
}

/// Open a window whose root is built by `root` and run it until it closes:
/// [`run_scoped`] with no app scope and no exit hook.
///
/// Call it on the main thread, once per process: winit makes one event
/// loop per process, and a second call returns [`RunError::EventLoop`].
///
/// It returns `Ok(())` once the window has closed, whichever way it was
/// asked to: its close button, the app menu's Quit (⌘Q), the OS's quit
/// request (the Dock's Quit, the app switcher's ⌘Q, a logout, a restart or
/// a shutdown), or a first `SIGINT` (Ctrl-C in a terminal) or `SIGTERM`
/// (`kill`); a second signal ends the process at once. By then the UI
/// thread has been joined, or detached after [`UI_THREAD_EXIT_TIMEOUT`],
/// and the window is gone; the process exits only when the app's `main`
/// ends, so the app saves after `run` returns. The OS waits for a
/// logout's or a shutdown's quit to finish, but not for ever: an app keeps
/// the save short.
///
/// AppKit's `terminate:` still ends the process inside `run` when it comes
/// from a quit request that arrives before the window opens (nothing of
/// the app's is open yet), from a menu item KUI did not build, or from
/// code that calls it: [`run_scoped`]'s exit hook runs first.
///
/// `root` runs once on the main thread, before the window's UI thread
/// starts, with a [`SetupCx`] holding the window's [`kui_core::phase::Lease`]
/// and first [`Viewport`]. It can add states and flags through the lease,
/// make off-thread cells against [`kui_core::phase::Lease::changes`], and use
/// the window's text engine, which is handed to the UI thread after it, and
/// returns the root node's body. The window's first frame writes everything.
///
/// With the `clock` feature it also starts a thread that loads the clock's
/// zone data (`kui_time::prewarm`) while the GPU device comes up.
///
/// # Errors
///
/// Size limits that cannot hold, no GPU device, no event loop, a window
/// that could not be opened, or a UI thread that panicked ([`RunError`]).
pub fn run<B, R>(options: WindowOptions, root: R) -> Result<(), RunError>
where
    B: Body,
    R: FnOnce(&mut SetupCx<'_>) -> B + 'static,
{
    run_scoped(options, |_| (), move |setup, _| root(setup), |_, _| {})
}

/// The GPU every window draws with: a Metal instance (the platform's
/// primary backends elsewhere), the high-performance adapter and the device
/// the windows share, its upload route logged.
///
/// # Errors
///
/// [`RunError::NoAdapter`] when no adapter or device is found.
fn open_gpu() -> Result<(wgpu::Instance, wgpu::Adapter, Arc<DeviceShared>), RunError> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::PRIMARY
        },
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .map_err(|error| RunError::NoAdapter(NoAdapter::NotFound(error.to_string())))?;
    let shared = DeviceShared::from_adapter(&adapter, &DeviceOptions::default())
        .map_err(RunError::NoAdapter)?;
    // The upload route keys on the backend (Metal), while the recorded rule
    // is to route by memory model, changed once a discrete GPU can be
    // measured. The device type gives the memory model (on Metal,
    // integrated means unified memory), so a discrete GPU on the mapped
    // route shows here.
    let info = shared.adapter_info();
    tracing::info!(
        adapter = %info.name,
        backend = ?info.backend,
        device_type = ?info.device_type,
        route = shared.route().name(),
        "GPU device ready"
    );
    // Release builds compile `info!` out, so the one case the rule above
    // waits on, a GPU that is not integrated on the mapped route, also
    // warns.
    if shared.route() == UploadRoute::Mapped && info.device_type != wgpu::DeviceType::IntegratedGpu
    {
        tracing::warn!(
            adapter = %info.name,
            device_type = ?info.device_type,
            "the mapped upload route on a GPU that is not integrated: the route is measured on unified memory only"
        );
    }
    Ok((instance, adapter, shared))
}

/// [`run`], with an app scope and an exit hook (host-seam note §3.3).
///
/// - **`scope`** runs once on the main thread, after the event loop and
///   the host's executors are made and before the event loop runs, with a
///   [`LaunchCx`]. It returns the app's scope: data and handles that are
///   `Send + Sync` (the host handle, a store, a tokio runtime's `Handle`),
///   never app logic and never a tokio `Runtime` itself: the app's
///   `main` owns that, and shuts it down with a bound after the run
///   returns. It is on the first frame's path (the window opens after it
///   returns): keep it short.
/// - **`root`** builds the window's root, as [`run`]'s does, with the scope
///   too.
/// - **`exit`** runs once on the main thread as the run ends, on every quit
///   route KUI sees once the event loop runs ([`ExitReason`]: the close
///   button, a quit request, a first signal, a UI thread that died in a
///   build that unwinds, AppKit's `terminate:`, a window that could not
///   open), with the scope and an [`ExitCx`]. By then the window's close
///   handlers ([`SetupCx::on_close`]) have run, or its UI thread was
///   detached at [`UI_THREAD_EXIT_TIMEOUT`] ([`ExitCx::closed_cleanly`]);
///   main-thread requests answer `Closed`, and the host worker still runs
///   ([`ExitCx::wait`]), stopping after the hook.
///
/// The run ends in this order: the window's UI thread runs its close
/// handlers and ends (joined, or detached past the bound); the main
/// thread's requests still queued answer `Lost`; the exit hook runs; the
/// host worker stops (after its current job, detached past the bound).
///
/// While it runs, `SIGINT` and `SIGTERM` (each still at its default
/// action: one the process handles or ignores is left alone) take the quit
/// route ([`ExitReason::Signal`]), and a second one, of either kind, ends
/// the process at once, even with the main thread blocked. Once the exit
/// hook's phase has begun, a first `SIGINT` does too, while a first
/// `SIGTERM` is absorbed: a supervisor's polite request keeps its grace
/// period (kui-host's [`SignalQuit`]). A process the app starts gets their
/// default actions back. Their earlier actions come back as it returns. A
/// caught signal can cut short, once, a call another thread is blocked in
/// (`EINTR`); the standard library and tokio retry.
///
/// A signal the app takes back during the run is its own from then on: a
/// handler of its own, `SIG_IGN`, or a library's (`tokio::signal`,
/// `signal-hook`). KUI no longer counts it, and the app ends the run
/// itself.
///
/// What no hook covers: `SIGKILL`, a force quit, a crash, a UI-thread
/// panic in a `panic = "abort"` build (KUI's release profile), a
/// main-thread panic inside the event loop's handlers (the window's root
/// included, which runs as the window opens), and AppKit's `terminate:`
/// called from inside one of those handlers (hop to the main queue first)
/// end the process, or unwind out of `run_scoped`, without the hook.
/// `SIGHUP` (the terminal closed) and `SIGQUIT` keep their default
/// actions. A child process forked without `exec` keeps the do-nothing
/// handler and no watch, so `SIGINT` and `SIGTERM` do nothing to it.
///
/// # Errors
///
/// As [`run`]'s. The scope is made only once the event loop is, so an
/// error before it (size limits, no GPU device, no event loop) runs
/// neither the scope nor the hook.
pub fn run_scoped<S, B>(
    options: WindowOptions,
    scope: impl FnOnce(&mut LaunchCx<'_>) -> S,
    root: impl FnOnce(&mut SetupCx<'_>, &Arc<S>) -> B + 'static,
    exit: impl FnOnce(Arc<S>, &mut ExitCx<'_>) + 'static,
) -> Result<(), RunError>
where
    S: Send + Sync + 'static,
    B: Body,
{
    let attributes = window_attributes(&options)?;
    // The OS's locale facts, first: the start read runs on the reader's
    // thread while the GPU comes up. A window that opens before it ends
    // waits for it, before the app's setup (`LiveLocale::opening`).
    let locale = LiveLocale::start();
    // The clock's zone data, off the main thread while the GPU comes up:
    // Jiff's bundled tzdb and the system zone, so a clock's first frame
    // parses nothing. A process that cannot start a thread goes on; its
    // first clock resolves the zone itself.
    #[cfg(feature = "clock")]
    let _ = std::thread::Builder::new()
        .name("kui-time-prewarm".to_owned())
        .spawn(kui_time::prewarm);
    let (instance, adapter, shared) = open_gpu()?;
    #[cfg_attr(
        not(target_os = "macos"),
        expect(unused_mut, reason = "set only on macOS")
    )]
    let mut builder = EventLoop::<Notice>::with_user_event();
    // kui-host's menu bar is the process's only menu (`App::resumed`).
    #[cfg(target_os = "macos")]
    winit::platform::macos::EventLoopBuilderExtMacOS::with_default_menu(&mut builder, false);
    let event_loop = builder
        .build()
        .map_err(|error| RunError::EventLoop(Box::new(error)))?;
    // The host's executor first, so the scope can ask; then the signals,
    // which send a quit through the loop's proxy from a dispatch thread.
    #[cfg(target_os = "macos")]
    let host = ProcessExecutor::system();
    #[cfg(not(target_os = "macos"))]
    let host = ProcessExecutor::unsupported();
    // The locale route tells the loop of each value it hands on; one
    // found before this is told now.
    if let Some(live) = &locale {
        let proxy = event_loop.create_proxy();
        live.route.set_post(move || {
            // An event loop that has exited ignores it.
            let _ = proxy.send_event(Notice::LocaleRead);
        });
    }
    let proxy = event_loop.create_proxy();
    let signals = SignalQuit::install(move || {
        // An event loop that has exited ignores it.
        let _ = proxy.send_event(Notice::Quit(ExitReason::Signal));
    });
    if signals.is_none() && cfg!(target_os = "macos") {
        tracing::warn!(
            "quit signals not watched (another run watches them, or the process handles or \
             ignores both): SIGINT and SIGTERM act as they did"
        );
    }
    let handle = host.handle();
    // Before the scope, which may open the first store and so make the
    // stores' save thread.
    crate::persist::install_thread_hook();
    // The window's session: one synchronous read, no retry, before the
    // scope, which is told how the last launch's restore ended (design
    // 1.12 §3.7).
    let (session, last_launch) = RunSession::launch(
        options.session.as_ref(),
        handle.identity().data_dir(),
        options.resizable,
    );
    let scope = Arc::new(scope(
        &mut LaunchCx::new(&handle).with_last_launch(last_launch),
    ));
    let mut app = App {
        proxy: event_loop.create_proxy(),
        attributes,
        options,
        make: Some(make_core(root, Arc::clone(&scope))),
        instance,
        adapter,
        shared,
        clock: Rc::new(RefCell::new(EventClock::new())),
        menu: None,
        clipboard: system_clipboard(),
        host,
        exit: Some(Box::new(move |cx: &mut ExitCx<'_>| exit(scope, cx))),
        ending: Ending::default(),
        exit_by: None,
        signals,
        locale,
        open: None,
        session,
        background: crate::persist::watch_background(),
        result: Ok(()),
    };
    // The app event route's Apple Events (a link with one of the app's
    // schemes, files to open), directly before the loop runs, so a link
    // that launches the app is caught; it waits for the window's setup
    // (host-seam note §3.4, kui-host's `app_events`). Off macOS nothing is
    // installed.
    let app_events = app.host.app_events().install();
    if app_events.is_none() && cfg!(target_os = "macos") {
        tracing::warn!(
            "app events not installed (another run holds them): links with the app's schemes \
             and opened files do not reach it"
        );
    }
    let ran = event_loop
        .run_app(&mut app)
        .map_err(|error| RunError::EventLoop(Box::new(error)));
    // The signals' earlier actions come back once the loop has run, and then
    // the app events go back to having no handler. Each guard drops as its
    // place is emptied or its binding ends, not through `drop(..)`: off
    // macOS neither holds anything (`clippy::drop_non_drop`).
    app.signals = None;
    {
        let _installed = app_events;
    }
    ran?;
    app.result
}

/// What the UI thread tells the main thread: that it ended, or that its
/// window owes host calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Notice {
    /// The loop returned.
    Ended,
    /// The loop panicked.
    Died,
    /// The window wrote host calls: the main thread makes them.
    Calls,
    /// macOS posted a motion or power preference change (`F-219`).
    SystemPreferences,
    /// The scroll bar's track-click choice changed to this (F-978).
    ScrollTrackJumps(bool),
    /// The app's active state changed: its watch kept the new one
    /// (`Open::app_active_seen`), which the notice reads, as the newest.
    AppActive,
    /// The menu bar's Quit, the OS's quit request ([`QuitRequests`]) or a
    /// quit signal ([`SignalQuit`]), and why.
    Quit(ExitReason),
    /// The window's first frame presented (the window loop's
    /// first-present hook): the session's restore is on screen. Sent only
    /// when the run has a session.
    FirstFrame,
    /// The locale route handed on new facts: the window is given the
    /// newest ([`Open::follow_locale`]).
    LocaleRead,
}

/// Wakes the main thread to make a window's host calls: through its text
/// view's wake source once the view is installed (an atomic latch and a
/// run-loop source signal, with no allocation), else through the event
/// loop's proxy (whose channel send allocates a block every few dozen
/// sends).
struct CallsSink {
    view: OnceLock<Arc<dyn ImeWake>>,
    proxy: EventLoopProxy<Notice>,
}

impl CallsSink {
    /// A window's host-call cell, waking the main thread through the
    /// returned sink: by `proxy` until [`Self::through`] names a view. Its
    /// host requests go through `route`.
    fn cell(
        proxy: EventLoopProxy<Notice>,
        route: Arc<dyn JobRoute>,
    ) -> (Arc<Self>, Arc<HostCallCell>) {
        let sink = Arc::new(Self {
            view: OnceLock::new(),
            proxy,
        });
        let cell = HostCallCell::new(
            HostWindowId::next(),
            Arc::clone(&sink) as Arc<dyn HostCallSink>,
        )
        .with_route(route);
        (sink, Arc::new(cell))
    }

    /// Wake through the text view's `wake` from now on; returns it, for
    /// the view's slot.
    fn through(&self, wake: Arc<dyn ImeWake>) -> Arc<dyn ImeWake> {
        let _ = self.view.set(Arc::clone(&wake));
        wake
    }
}

impl HostCallSink for CallsSink {
    fn queue(&self, _id: HostWindowId) {
        match self.view.get() {
            Some(wake) => wake.wake(),
            // An event loop that has exited ignores it.
            None => {
                let _ = self.proxy.send_event(Notice::Calls);
            }
        }
    }
}

/// Makes the window's core, on the main thread, from its viewport, its
/// loop's wake slot, its settings, its opening appearance, its drawing,
/// the remembered values its session restored (given to the window before
/// the app's setup reads them) and the OS's locale facts it opens with.
type MakeCore = Box<
    dyn FnOnce(
        Viewport,
        &Arc<WakeSlot>,
        Config,
        SystemAppearance,
        Drawing,
        Restored,
        Option<LocaleFacts>,
    ) -> CoreWindow,
>;

/// The first window's maker: `root` runs as its setup with the app's
/// `scope`, after the remembered values its session restored are in the
/// window's table, so setup reads them, and with the OS's locale facts.
fn make_core<S, B>(
    root: impl FnOnce(&mut SetupCx<'_>, &Arc<S>) -> B + 'static,
    scope: Arc<S>,
) -> MakeCore
where
    S: Send + Sync + 'static,
    B: Body,
{
    Box::new(
        move |viewport,
              wake: &Arc<WakeSlot>,
              config,
              appearance,
              drawing,
              restored: Restored,
              facts: Option<LocaleFacts>| {
            let root = move |setup: &mut SetupCx<'_>| {
                restored.restore(setup);
                root(setup, &scope)
            };
            CoreWindow::open(
                viewport,
                wake,
                config,
                appearance,
                facts.as_ref(),
                root,
                Some(drawing),
            )
        },
    )
}

struct App {
    proxy: EventLoopProxy<Notice>,
    /// The window's attributes, from `options` ([`window_attributes`]).
    attributes: WindowAttributes,
    options: WindowOptions,
    /// Taken when the window opens.
    make: Option<MakeCore>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    shared: Arc<DeviceShared>,
    /// Stamps every window's input: one per host, shared with the text
    /// view, and borrowed only while it stamps.
    clock: Rc<RefCell<EventClock>>,
    /// The menu bar, with the OS's quit requests, which it sends here as
    /// [`Notice::Quit`], from the first resume on (`None` before it, and
    /// off macOS).
    menu: Option<MenuBar>,
    /// The system pasteboard, which Paste reads and Copy and Cut write, on
    /// this thread ([`system_clipboard`]).
    clipboard: Option<Arc<dyn ClipboardService>>,
    /// The process executor (host-seam note §3.2): runs each window's main
    /// host requests, on this thread, in its own run-loop source's
    /// callback, never inside winit's handler. Made before the event loop
    /// runs; stopped at exit, around the exit hook. Off macOS it has no
    /// services: every request answers `Unsupported`.
    host: Rc<ProcessExecutor>,
    /// The app's exit hook, with its scope ([`run_scoped`]): taken and run
    /// once, in [`ApplicationHandler::exiting`].
    exit: Option<ExitHook>,
    /// Why the run ends, and whether its window closed cleanly.
    ending: Ending,
    /// The end of the exit's one budget: the close's bound, set by the
    /// first close (`closing`, or [`UI_THREAD_EXIT_TIMEOUT`] from a close
    /// with none). After the exit hook, the host worker drains in what is
    /// left of it ([`drain_budget`], B6); the hook's own time is not
    /// counted. The UI thread's join has its own wait, which ends at this
    /// bound only when the close began with the run's `closing`.
    exit_by: Option<Instant>,
    /// The quit signals' watch: armed as the exit begins, so one Ctrl-C
    /// ends an exit that hangs; dropped once the loop has run.
    signals: Option<SignalQuit>,
    /// The OS's locale facts, read on their own thread (`None` off macOS, or
    /// when the thread did not start): the region's formats once, as the run
    /// starts; today and the time zone also at each midnight, when the clock
    /// is set and when the window shows again.
    locale: Option<LiveLocale>,
    open: Option<Open>,
    /// The window's session (design 1.12 §3.7): read before the app's
    /// scope, applied as the window opens, finished at its first frame;
    /// `None` when the run has none.
    session: Option<RunSession>,
    /// Starts the stores' pending saves when the app resigns active or
    /// hides ([`crate::persist::watch_background`]): made at launch,
    /// dropped as the close begins ([`App::close`]). `None` without the
    /// `session` feature and off macOS.
    background: Option<BackgroundWatch>,
    result: Result<(), RunError>,
}

/// The app's exit hook, holding its scope ([`run_scoped`]).
type ExitHook = Box<dyn FnOnce(&mut ExitCx<'_>)>;

/// Why the run ends ([`ExitReason`]) and whether every window's UI thread
/// ended before the exit hook ([`ExitCx::closed_cleanly`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ending {
    /// The route recorded ([`Self::record`]'s precedence); `None` until
    /// one is.
    reason: Option<ExitReason>,
    /// No window's UI thread was detached at the bound or panicked.
    clean: bool,
}

impl Default for Ending {
    fn default() -> Self {
        Self {
            reason: None,
            clean: true,
        }
    }
}

impl Ending {
    /// The run ends by `route`. Precedence: a death (the window's close
    /// handlers did not all run), then AppKit's `terminate:` (the process
    /// ends as the hook returns) or a window that did not open (a fact
    /// about the window, not a route), then the system's quit (the OS
    /// waits, not for ever), then the first of the rest (a quit after the
    /// close button is still a closed window).
    fn record(&mut self, route: ExitReason) {
        if self.reason.is_none_or(|now| rank(route) > rank(now)) {
            self.reason = Some(route);
        }
    }

    /// The event loop is ending, and `by_kui` says whether KUI ended it
    /// (winit's exit flag, which every end KUI starts sets: a close, a
    /// quit with no window, a window that did not open). When not, code
    /// outside KUI called AppKit's `terminate:`: AppKit closed the window
    /// first (read as a close), and ends the process as the exit hook
    /// returns. Returns whether it was AppKit's.
    ///
    /// A `terminate:` that lands in the run-loop turn after KUI's `exit()`
    /// (the flag set, the loop not yet returned: winit stops at the turn's
    /// end) reads KUI's route, not `Terminated`, and a hook panic then
    /// unwinds into AppKit's call, which aborts. The window is one turn
    /// wide and needs a foreign `terminate:` and a hook panic both.
    fn loop_ends(&mut self, by_kui: bool) -> bool {
        if !by_kui {
            self.record(ExitReason::Terminated);
        }
        !by_kui
    }

    /// A window's UI thread ended as `exit` says: one detached at the
    /// bound may still be in its close handlers, and one that panicked did
    /// not run them all.
    fn closed(&mut self, exit: UiThreadExit) {
        match exit {
            UiThreadExit::Returned => {}
            UiThreadExit::Detached => self.clean = false,
            UiThreadExit::Panicked => {
                self.clean = false;
                self.record(ExitReason::Died);
            }
        }
    }

    /// The window could not be opened: its root may have run and
    /// registered close handlers that never will.
    fn not_opened(&mut self) {
        self.record(ExitReason::NotOpened);
        self.clean = false;
    }

    /// Why the run ends: an exit no route recorded is AppKit's
    /// `terminate:`, called by code outside KUI.
    fn reason(self) -> ExitReason {
        self.reason.unwrap_or(ExitReason::Terminated)
    }
}

/// A route's rank in [`Ending::record`]'s precedence: higher wins.
const fn rank(route: ExitReason) -> u8 {
    match route {
        ExitReason::Died => 3,
        ExitReason::Terminated | ExitReason::NotOpened => 2,
        ExitReason::System => 1,
        _ => 0,
    }
}

/// Why a quit request ends the run: a logout, a restart or a shutdown is
/// the system's; anything else the user asked for.
const fn quit_reason(kind: QuitKind) -> ExitReason {
    match kind {
        QuitKind::System => ExitReason::System,
        _ => ExitReason::Quit,
    }
}

/// The least the host worker's drain at exit is given ([`drain_budget`]):
/// a close handler that hands off its Keychain write late in the close's
/// bound, or a UI thread detached at it, leaves the drain nothing, and a
/// first Keychain call in a process takes about 16 to 22 ms (B3's probe,
/// B6's example). 100 ms covers a store and a read with room for a loaded
/// machine. It costs nothing when the worker is idle: the drain ends as
/// soon as the thread does. `ExitCx`'s docs (scope.rs) name the figure:
/// keep them in step.
const WORKER_DRAIN_FLOOR: Duration = Duration::from_millis(100);

/// The host worker's drain budget at exit, read at `now`, before the exit
/// hook runs (its own time is not counted): what is left until `exit_by`
/// (the close's bound; with no close recorded, a whole
/// [`UI_THREAD_EXIT_TIMEOUT`] from `now`), and never less than
/// [`WORKER_DRAIN_FLOOR`]. The exit so takes at most the close's bound,
/// plus the hook, plus the floor when the worker still has work, plus,
/// with the `session` feature, the stores' flush (`PERSIST_FLUSH_BOUND`).
fn drain_budget(exit_by: Option<Instant>, now: Instant) -> Duration {
    exit_by
        .unwrap_or(now + UI_THREAD_EXIT_TIMEOUT)
        .saturating_duration_since(now)
        .max(WORKER_DRAIN_FLOOR)
}

/// The run's last steps, once its window has closed (host-seam note §3.3,
/// step 5): the main thread's requests still queued answer `Lost` and a
/// new one `Closed` (this thread is the one exiting); the app's `hook`
/// runs, with the host worker still running, so it can wait for worker
/// work; then the worker drains: it serves what is queued (a Keychain
/// write a close handler or the hook sent for its effect), within `left`
/// ([`drain_budget`], read before the hook: its own time is not counted),
/// and stops; past it, what still waits answers `Lost`, and a job still
/// running is detached.
///
/// With kui-app's `session` feature, between the hook and the worker's
/// stop, every kui-persist store is flushed, within `PERSIST_FLUSH_BOUND`
/// ([`crate::persist::flush_at_exit`]), whether the hook returned or
/// panicked.
///
/// A panic in the hook still stops the worker, then goes on unwinding;
/// inside AppKit's `terminate:` (`terminating`) it is logged instead, as
/// an unwind into AppKit's call (winit's `extern "C"` method) aborts the
/// process, and the process ends as this returns anyway.
fn end_run(
    host: &ProcessExecutor,
    hook: Option<ExitHook>,
    ending: Ending,
    left: Duration,
    terminating: bool,
) {
    host.stop_main();
    let hooked = hook.map(|hook| {
        let handle = host.handle();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            hook(&mut ExitCx::new(ending.reason(), &handle, ending.clean));
        }))
    });
    // Every store in the process, once, on every route: after the close
    // handlers and the hook, whether it returned, panicked or was none, and
    // whether the close was clean, and before the worker stops. Bounded, and
    // it takes no store's lock (design 1.12 §3.6).
    crate::persist::flush_at_exit();
    let _ = host.stop_worker(left);
    if let Some(Err(panic)) = hooked {
        if !terminating {
            std::panic::resume_unwind(panic);
        }
        tracing::error!("the exit hook panicked inside AppKit's terminate:; the process ends");
        // Its drop could panic too, and the process ends next.
        std::mem::forget(panic);
    }
}

/// A window as the process executor serves it: its cell, and the host calls
/// it owes, made on its window before its jobs run.
#[cfg(target_os = "macos")]
struct MainJobs {
    /// The window, which the executor does not keep alive.
    window: Weak<Window>,
    calls: Arc<HostCallCell>,
    clipboard: Option<Arc<dyn ClipboardService>>,
    /// Set as the window's close begins (`Open::close_begun`).
    close_begun: Rc<Cell<bool>>,
    /// The window's channel, for the loss of key and the pointer taken
    /// the host sends.
    outbox: Rc<Outbox>,
    clock: Rc<RefCell<EventClock>>,
    /// The window's text view, which keeps the press a window drag hands
    /// to AppKit.
    text: Option<TextViewRef>,
}

#[cfg(target_os = "macos")]
impl MainWindow for MainJobs {
    fn cell(&self) -> &HostCallCell {
        &self.calls
    }

    fn make_calls(&self) {
        if let Some(window) = self.window.upgrade() {
            let target = WindowCalls {
                window: &window,
                clipboard: self.clipboard.as_deref(),
            };
            make_owed_host_calls([(&*self.calls, &target)]);
        }
    }

    /// The window a panel shows on as a sheet, while it lives. The
    /// reference is the main thread's, briefly (D4).
    fn window(&self) -> Option<Arc<Window>> {
        self.window.upgrade()
    }

    /// The close has begun: the window is hidden, or hides now, and takes
    /// no new sheet.
    fn closing(&self) -> bool {
        self.close_begun.get()
    }

    /// The window's last sheet left with key elsewhere: the loss of key it
    /// missed goes down its channel behind its input, stamped at its
    /// receipt. Main thread, outside any borrow of the clock (in a sheet's
    /// completion or the executor's pass).
    fn send_focus_lost(&self) {
        let timestamp = self.clock.borrow_mut().receipt();
        self.outbox
            .send(HostEvent::Input(InputEvent::WindowFocusLost {
                cause: kui_host::input::FocusLossCause::Elsewhere,
                timestamp,
            }));
    }

    /// The text view's kept press, to AppKit's window drag, while the
    /// window lives.
    fn drag_window(&self) -> bool {
        self.window.upgrade().is_some_and(|window| {
            kui_host::window::title_bar::drag_window(&window, self.text.as_deref())
        })
    }

    fn title_bar_action(&self) {
        if let Some(window) = self.window.upgrade() {
            kui_host::window::title_bar::title_bar_action(&window);
        }
    }

    /// The pointer taken, down the window's channel behind its input,
    /// stamped at its receipt, as the loss of key is.
    fn send_pointer_lost(&self) {
        let timestamp = self.clock.borrow_mut().receipt();
        self.outbox
            .send(HostEvent::Input(InputEvent::PointerCaptureLost {
                timestamp,
            }));
    }
}

/// The system pasteboard, or `None` (logged) when there is none: a Paste
/// then beeps, and a Copy is dropped.
fn system_clipboard() -> Option<Arc<dyn ClipboardService>> {
    match SystemClipboardService::new() {
        Ok(clipboard) => Some(Arc::new(clipboard)),
        Err(error) => {
            tracing::warn!(%error, "no system pasteboard: Paste, Copy and Cut do nothing");
            None
        }
    }
}

/// The open window.
struct Open {
    /// Kept on the main thread until the UI thread has ended, so the last
    /// reference drops here (D4); kept for good after a detach ([`end`]).
    window: Arc<Window>,
    /// The window's channel, shared with the text view's host.
    outbox: Rc<Outbox>,
    /// Joined or detached by [`App::close`], which takes the `Open`.
    thread: UiThreadHandle,
    translator: InputTranslator,
    /// The display and max drawable size the loop was last given.
    display: Option<DisplayTarget>,
    /// The presentation the loop was last given.
    presentation: WindowPresentation,
    /// The OS Reduce Motion flag the loop was last given (`F-219`).
    reduce_motion: bool,
    /// The OS Low Power Mode flag the loop was last given (`F-219`).
    low_power: bool,
    /// The number of the newest locale facts the loop took
    /// ([`kui_locale::LocaleFacts::seq`]): the window opened with them, or
    /// the channel took them ([`Self::follow_locale`]).
    locale_sent: u64,
    /// The OS notifications for Reduce Motion and Low Power Mode, observed
    /// while the window is open (`None` off macOS).
    _preferences: Option<SystemPreferencesObserver>,
    /// The OS input settings the loop was last given (F-928); the core's
    /// own until the first is taken.
    input_preferences: InputPreferences,
    /// The track-click choice's observer (F-978), made as the window opens
    /// and dropped with it, so it never outlives the window (`None` off
    /// macOS).
    _scroll_observer: Option<ScrollTrackJumpsObserver>,
    /// Whether the app is active, as the loop was last given it; active
    /// (the core's own) until the first is taken.
    app_active: bool,
    /// The app's state as its watch last saw it, on the main thread: read
    /// before each window event is handed on ([`hand_on`]) and at the
    /// watch's notice.
    app_active_seen: Arc<AtomicBool>,
    /// The app's will-resign and did-become-active notifications, observed
    /// while the window is open (`None` off macOS).
    _active_watch: Option<ActiveWatch>,
    /// The window's scale: the one it opened at, then each change that was
    /// not stale ([`scale_step`]).
    scale: f64,
    /// A stale scale change was just dropped ([`scale_step`]).
    scale_dropped: bool,
    /// The close asked the loop to end: the main thread gives up waiting
    /// for the UI thread at this instant.
    closing: Option<Instant>,
    /// Set as the close begins, before the window hides: from then on a
    /// panel asked for it answers `NoWindow` (the process executor reads
    /// it through its `MainWindow`).
    close_begun: Rc<Cell<bool>>,
    /// The host calls the window writes (its cursor, background, beep and
    /// copies).
    calls: Arc<HostCallCell>,
    /// The pasteboard the window's copies go to.
    clipboard: Option<Arc<dyn ClipboardService>>,
    /// The device's raster worker, for a window with text: stopped as the
    /// window closes, after its UI thread.
    _glyphs: Option<GlyphWorker>,
    /// The view over winit's that routes keys through the text system.
    text: Option<TextViewRef>,
    /// Numbers the window's text inputs, shared with the text view's host.
    numbers: Rc<TextNumbers>,
    /// The window's part of the session: its restore frame, its
    /// notifications' observer, what it last recorded (`None` with no
    /// session).
    placement: Option<OpenPlacement>,
}

/// Numbers a window's text inputs as the main thread sends them, from 1,
/// in the channel's order (`kui_core::input::TextEntry`): the text view's
/// and the translator's alike, both sent on the main thread.
///
/// A refused send leaves a gap, which the UI thread never needs filled.
#[derive(Debug, Default)]
struct TextNumbers {
    /// The last number given.
    last: Cell<u64>,
    /// The number of the input that started the view's composition.
    comp_start: Cell<u64>,
}

impl TextNumbers {
    /// The next input's place: in the view's composition when it
    /// `continues` one, else starting its own.
    fn next(&self, continues: bool) -> TextEntry {
        let seq = self.last.get() + 1;
        self.last.set(seq);
        let comp_start = if continues && self.comp_start.get() != 0 {
            self.comp_start.get()
        } else {
            self.comp_start.set(seq);
            seq
        };
        TextEntry { seq, comp_start }
    }

    /// `input`'s place: a command is part of no composition, and any other
    /// input continues the view's when it `continues` one.
    fn entry(&self, input: &TextInputEvent, continues: bool) -> TextEntry {
        if matches!(input, TextInputEvent::Command(_)) {
            self.next_alone()
        } else {
            self.next(continues)
        }
    }

    /// The next input's place, as part of no composition: the view's
    /// composition, if any, goes on past it.
    fn next_alone(&self) -> TextEntry {
        let seq = self.last.get() + 1;
        self.last.set(seq);
        TextEntry {
            seq,
            comp_start: seq,
        }
    }
}

/// How soon the main thread tries the channel again while its outbox
/// holds events.
const OUTBOX_RETRY: Duration = Duration::from_millis(2);

/// The longest opening a window waits for the start read of the user's
/// locale.
///
/// The read takes about 15 ms and starts before the GPU, so a window
/// usually waits for nothing. One that opens first waits for the read
/// itself: a window that opens late shows the right formats, one that does
/// not wait shows the wrong ones and then changes them. The cap is only for
/// a read that hangs.
const LOCALE_START_CAP: Duration = Duration::from_secs(1);

/// The run's live locale (macOS).
///
/// The reader thread, what a window opens with, and the OS's notice that
/// the clock was set. Dropped as the run ends: the route then hands nothing
/// more on.
struct LiveLocale {
    route: LocaleRoute,
    #[cfg(target_os = "macos")]
    _clock_set: ClockSetObserver,
}

impl LiveLocale {
    /// The reader thread, then the start read on it. `None` off macOS, or
    /// when no thread starts.
    fn start() -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            let route = LocaleRoute::spawn(OsReads::new(zone_moved))?;
            let kicks = route.clone();
            let clock_set = ClockSetObserver::new(move || kicks.kick(LocaleKinds::DAY));
            route.kick(LocaleKinds::ALL);
            Some(Self {
                route,
                _clock_set: clock_set,
            })
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// The facts a window opens with, waited for at most
    /// [`LOCALE_START_CAP`], once, on the main thread before the app's
    /// setup, so what setup formats is right too. Past the cap the window
    /// opens on what was read so far, logged; the read is then handed over
    /// as an event when it ends ([`Notice::LocaleRead`]), and the app's
    /// locale handlers run.
    fn opening(&self) -> Option<LocaleFacts> {
        let take = self.route.wait_start(LOCALE_START_CAP);
        note_start_take(&take);
        take.facts
    }

    /// The window shows again: it may have been covered through a midnight
    /// or a move to another time zone, with the machine asleep. Read again
    /// off this thread; an equal read sends nothing.
    fn shown_again(&self) {
        self.route.kick(LocaleKinds::ZONE.union(LocaleKinds::DAY));
    }
}

/// Log what opening the window waited for the locale.
fn note_start_take(take: &StartTake) {
    if take.ended {
        tracing::debug!(waited = ?take.waited, "the user's locale was read");
    } else {
        tracing::warn!(
            waited = ?take.waited,
            "the OS did not give the user's locale: the window opens with ASCII formats, until it does"
        );
    }
}

impl Drop for LiveLocale {
    fn drop(&mut self) {
        self.route.close();
    }
}

/// The system time zone moved: the clock's zone is read again on the
/// locale reader's thread, before the window hears of it, so a clock
/// painted for the new zone already reads it.
#[cfg(target_os = "macos")]
fn zone_moved() {
    #[cfg(feature = "clock")]
    kui_time::refresh_local();
}

/// How many events the outbox holds before it drops pointer moves (a UI
/// thread that stopped draining); every other event is still kept.
const OUTBOX_MAX: usize = 1024;

/// A window's events on their way to its UI thread: the channel, and the
/// events waiting for room in it. An event the channel refuses waits here,
/// unless it is a pointer move, which the next one supersedes: a dropped
/// key-up would leave a key held, a dropped Tab would send the typing after
/// it to another field, and a dropped text input would leave the text
/// system's composition and the field apart. While any waits, every event
/// sent queues behind it, so none overtakes it; past [`OUTBOX_MAX`] waiting,
/// pointer moves are dropped.
///
/// Once the window's loop has ended (the exit, its UI thread's death, or a
/// thread that never started) its channel is closed, and the app events it
/// can no longer take are counted and warned of ([`Self::lose`]): one sent
/// then, and those waiting here when a flush finds it closed. Those still
/// waiting at the exit are counted by [`Self::end`], which the runner's
/// close calls once the UI thread has ended (the text view keeps a share of
/// the outbox, and a detached thread's view is never freed), or by the
/// outbox's drop if it comes first. (Those still in the channel when its
/// receiver dropped are counted there: kui-host's `create_window_channel`.)
struct Outbox {
    events: WindowEventTx,
    /// The events waiting, oldest first. The first to wait was not a pointer
    /// move; after a flush the channel took only part of, any may be first.
    waiting: RefCell<VecDeque<HostEvent>>,
    /// The channel refused the last event sent: the warning for this run of
    /// refusals is logged.
    refusing: Cell<bool>,
    /// More than [`OUTBOX_MAX`] events waited since the outbox was last
    /// empty: the warning for it is logged.
    over: Cell<bool>,
    /// App events lost to the closed channel ([`Self::lose`]).
    lost_apps: Cell<u64>,
}

impl Outbox {
    fn new(events: WindowEventTx) -> Self {
        Self {
            events,
            waiting: RefCell::new(VecDeque::new()),
            refusing: Cell::new(false),
            over: Cell::new(false),
            lost_apps: Cell::new(0),
        }
    }

    /// Send `event` down the channel, or behind the events waiting;
    /// whether it reaches the loop, sent or waiting (a dropped pointer move
    /// does not). A closed channel means the loop has ended.
    fn send(&self, event: HostEvent) -> bool {
        let kept = !matches!(event, HostEvent::Input(InputEvent::MouseMoved { .. }));
        let mut waiting = self.waiting.borrow_mut();
        if !waiting.is_empty() {
            if kept || waiting.len() < OUTBOX_MAX {
                if waiting.len() >= OUTBOX_MAX && !self.over.replace(true) {
                    tracing::warn!(
                        "the window's outbox holds {OUTBOX_MAX} events: it keeps every event \
                         but a pointer move until the UI thread drains the channel"
                    );
                }
                waiting.push_back(event);
                return true;
            }
            self.refused();
            return false;
        }
        match self.events.send(event) {
            Ok(()) => {
                self.refusing.set(false);
                true
            }
            Err(TrySendError::Full(event)) => {
                self.refused();
                if kept {
                    waiting.push_back(event);
                }
                kept
            }
            Err(TrySendError::Closed(event)) => {
                self.lose([&event], ENDED);
                false
            }
        }
    }

    /// Send the events waiting, oldest first, until the channel refuses
    /// one. Returns whether any still waits. An outbox it empties gives
    /// back the room a long stall grew past [`OUTBOX_MAX`].
    fn flush(&self) -> bool {
        let mut waiting = self.waiting.borrow_mut();
        while let Some(event) = waiting.pop_front() {
            match self.events.send(event) {
                Ok(()) => {}
                Err(TrySendError::Full(event)) => {
                    waiting.push_front(event);
                    return true;
                }
                Err(TrySendError::Closed(event)) => {
                    self.lose(std::iter::once(&event).chain(waiting.iter()), ENDED);
                    waiting.clear();
                }
            }
        }
        if waiting.capacity() > OUTBOX_MAX {
            waiting.shrink_to(OUTBOX_MAX);
        }
        self.over.set(false);
        false
    }

    /// Whether any event waits.
    fn waits(&self) -> bool {
        !self.waiting.borrow().is_empty()
    }

    /// The first refusal of a run is logged.
    fn refused(&self) {
        if !self.refusing.replace(true) {
            tracing::warn!(
                "the window's event channel is full: events wait, and pointer moves are \
                 dropped, until the UI thread drains it"
            );
        }
    }

    /// The app events still waiting at the exit, which will never be sent:
    /// counted ([`Self::lose`]) and let go. A second call counts nothing.
    fn end(&self) {
        let waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        self.lose(&waiting, AT_EXIT);
    }

    /// Count the app events among `events`, lost for the reason `why` (a
    /// link or files the app never handles): the outbox's first such loss
    /// is warned of, later ones logged at debug.
    fn lose<'a>(&self, events: impl IntoIterator<Item = &'a HostEvent>, why: &str) {
        let lost = events
            .into_iter()
            .filter(|event| matches!(event, HostEvent::App(_)))
            .count() as u64;
        if lost == 0 {
            return;
        }
        let before = self.lost_apps.replace(self.lost_apps.get() + lost);
        if before == 0 {
            tracing::warn!(
                lost,
                "app events dropped: {why}; later ones are logged at debug"
            );
        } else {
            tracing::debug!(lost, total = before + lost, "app events dropped: {why}");
        }
    }
}

/// Why [`Outbox::lose`] counts app events refused by the closed channel.
const ENDED: &str =
    "the window's loop has ended (the exit, or its UI thread died or never started)";

/// Why [`Outbox::end`] counts the app events still waiting.
const AT_EXIT: &str = "still waiting in the outbox at the exit";

impl Drop for Outbox {
    /// The events still waiting go with the outbox ([`Self::end`]; nothing
    /// is left if the exit counted them).
    fn drop(&mut self) {
        self.end();
    }
}

/// The app's side of the text view: the window's host calls, its channel,
/// the host's clock and the pasteboard.
struct MainText {
    /// The window, which the view does not keep alive.
    window: Weak<Window>,
    calls: Arc<HostCallCell>,
    outbox: Rc<Outbox>,
    clock: Rc<RefCell<EventClock>>,
    numbers: Rc<TextNumbers>,
    clipboard: Option<Arc<dyn ClipboardService>>,
}

impl TextHost for MainText {
    fn commands(&self) -> &CommandWords {
        self.calls.commands()
    }

    fn titles(&self) -> &MenuTitles {
        self.calls.titles()
    }

    fn make_calls(&self) -> u32 {
        if let Some(window) = self.window.upgrade() {
            let target = WindowCalls {
                window: &window,
                clipboard: self.clipboard.as_deref(),
            };
            make_owed_host_calls([(&*self.calls, &target)]);
        }
        self.outbox.flush();
        // Read after the calls, also with the window gone: the mark the
        // next Paste carries.
        self.calls.clipboard_taken()
    }

    fn send(&self, input: TextInputEvent, from: TextFrom) -> TextEntry {
        // The borrow ends before the send. The stamp takes the key-down's
        // time the view holds, else reads the current event, a property
        // read that cannot call back into the view or winit.
        let timestamp = {
            let mut clock = self.clock.borrow_mut();
            match (from.at, from.key) {
                (Some(at), _) => clock.stamp_key(OsInputKind::Ime, at),
                (None, Some(_)) => clock.stamp(OsInputKind::Ime),
                (None, None) => clock.receipt(),
            }
        };
        let entry = self.numbers.entry(&input, from.continues);
        self.outbox.send(HostEvent::Input(InputEvent::Text {
            input,
            entry,
            typed: from.key,
            timestamp,
        }));
        entry
    }

    fn command(
        &self,
        command: Command,
        text: String,
        seen: u32,
        repeat: bool,
        key: Option<KeyTime>,
    ) {
        // As `send`'s: the borrow ends before the send. No current event is
        // read: the view hands over the key-down's time.
        let timestamp = {
            let mut clock = self.clock.borrow_mut();
            match key {
                Some(at) => clock.stamp_key(OsInputKind::Key, at),
                None => clock.receipt(),
            }
        };
        self.outbox.send(HostEvent::Input(InputEvent::Command {
            command,
            text,
            seen,
            repeat,
            timestamp,
        }));
    }

    fn read_clipboard(&self) -> Option<String> {
        self.clipboard.as_deref().and_then(read_clipboard)
    }

    fn menu_took(&self, at: KeyTime) {
        // As `command`'s: the key-down's time, the borrow ended first.
        let timestamp = self.clock.borrow_mut().stamp_key(OsInputKind::Key, at);
        self.outbox
            .send(HostEvent::Input(InputEvent::MenuTook { timestamp }));
    }
}

/// The window's attributes for `options`: hidden until its loop starts,
/// its title and resizability, and its content size clamped into its
/// limits, all in points. winit hands AppKit points as they are (a
/// logical size converts at no scale), and AppKit keeps the limits in
/// points through a scale change.
///
/// # Errors
///
/// [`RunError::SizeLimits`] when the limits cannot hold.
fn window_attributes(options: &WindowOptions) -> Result<WindowAttributes, RunError> {
    let WindowOptions {
        min_size: min,
        max_size: max,
        ..
    } = *options;
    // A side below zero, or NaN, is no size; an infinite minimum no window
    // can meet.
    let refused = |side: f32| side.is_nan() || side < 0.0;
    let bad_min =
        min.is_some_and(|min| refused(min.width) || refused(min.height) || !min.is_finite());
    let bad_max = max.is_some_and(|max| refused(max.width) || refused(max.height));
    let crossed = matches!((min, max), (Some(min), Some(max))
        if min.width > max.width || min.height > max.height);
    if bad_min || bad_max || crossed {
        return Err(RunError::SizeLimits { min, max });
    }
    let size = opening_size(options);
    let attributes = Window::default_attributes()
        .with_title(options.title.clone())
        .with_visible(false)
        .with_resizable(options.resizable)
        .with_inner_size(points(size));
    let attributes = match min {
        Some(min) => attributes.with_min_inner_size(points(min)),
        None => attributes,
    };
    Ok(match max {
        Some(max) => attributes.with_max_inner_size(points(max)),
        None => attributes,
    })
}

/// The content size a window opens at: its options' size, inside its
/// limits (the minimum wins).
fn opening_size(options: &WindowOptions) -> Size {
    let size = options
        .max_size
        .map_or(options.size, |max| options.size.min(max));
    options.min_size.map_or(size, |min| size.max(min))
}

/// `size` in points, for winit. An infinite side becomes `f32::MAX`,
/// winit's own value for no maximum: for the maximum, an unbounded axis.
/// The opening size goes through it too, unchanged when finite (it is not
/// checked: a NaN or infinite one reaches winit as it did before).
fn points(size: Size) -> LogicalSize<f64> {
    let bounded = |side: f32| f64::from(if side.is_finite() { side } else { f32::MAX });
    LogicalSize::new(bounded(size.width), bounded(size.height))
}

/// The viewport of a content `size` in device pixels at `scale`.
fn viewport(size: PhysicalSize<u32>, scale: f64) -> Viewport {
    Viewport {
        width: size.width,
        height: size.height,
        scale: scale as f32,
    }
}

/// The surface's options and the renderer's config for a window of
/// `options` ([`renderer`]). The composite is a render pass, so the drawable asks no
/// usage but `RENDER_ATTACHMENT` and the layer keeps `framebufferOnly`;
/// the renderer clears to the background ([`clear_colour`]).
fn drawing_options(options: &WindowOptions) -> (SurfaceOptions, WindowConfig) {
    let surface = SurfaceOptions {
        format: Some(RetainedTarget::FORMAT),
        extra_usages: wgpu::TextureUsages::empty(),
        background: options.background,
    };
    (surface, renderer(options))
}

/// The geometry of a content `size` in device pixels at `scale`.
fn geometry(size: PhysicalSize<u32>, scale: f64) -> WindowGeometry {
    WindowGeometry::new(
        Size::new(
            (f64::from(size.width) / scale) as f32,
            (f64::from(size.height) / scale) as f32,
        ),
        scale,
    )
}

/// The loop's period before the pacer knows the display: the monitor's
/// refresh, or kui-frame's default.
fn period(window: &Window) -> Duration {
    window
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .filter(|millihertz| *millihertz > 0)
        .map_or(kui_frame::vsync::DEFAULT_PERIOD, |millihertz| {
            Duration::from_secs_f64(1_000.0 / f64::from(millihertz))
        })
}

/// The display and maximum drawable size the loop follows, when kui-host can
/// read them.
fn display_target(window: &Window) -> Option<DisplayTarget> {
    WindowDisplay::for_window(window).and_then(|display| display.display_target())
}

/// The screen's maximum drawable size in device pixels at open, falling back
/// to `DisplayInfo` when `WindowDisplay` is unavailable off macOS.
fn screen_max_drawable_px(window: &Window, target: Option<DisplayTarget>) -> Option<(u32, u32)> {
    target
        .and_then(|display| display.max_drawable_px)
        .or_else(|| DisplayInfo::for_window(window).and_then(|info| info.max_drawable_px))
}

/// The window's presentation, as winit has it: winit marks the window full
/// screen as AppKit starts the move in (before the resizes into it), and
/// windowed once the move out has ended. A zoomed window counts as
/// windowed.
fn presentation(window: &Window) -> WindowPresentation {
    if window.fullscreen().is_some() {
        WindowPresentation::Fullscreen
    } else {
        WindowPresentation::Windowed
    }
}

/// Build the window surface's [`DeviceAccess`] on [`DeviceShared`]'s
/// device-wide maintain lock: a submit returns its [`wgpu::SubmissionIndex`]
/// (F-89), which the window notes as its band submission (`None` on a lost
/// device, which the window's next frame reads as lost), and a
/// configure waits out the other windows' submits.
fn device_access(shared: &Arc<DeviceShared>) -> DeviceAccess {
    let (submit_on, configure_on) = (Arc::clone(shared), Arc::clone(shared));
    DeviceAccess {
        submit: Box::new(move |commands| submit_on.submit(commands)),
        configure: Box::new(move |surface, config| configure_on.configure(surface, config)),
    }
}

impl App {
    /// Make the window, its surface, channel and link, start its UI thread,
    /// and show it.
    #[allow(
        clippy::too_many_lines,
        reason = "one ordered bring-up: the text view goes over winit's view before the surface's layer"
    )]
    fn open(
        &self,
        event_loop: &ActiveEventLoop,
        make: MakeCore,
        mut session: Option<&mut RunSession>,
    ) -> Result<Open, OpenError> {
        let options = &self.options;
        // The session's placement, resolved against the screens connected
        // now; the attributes as they are without one (design 1.12 §3.7).
        let (attributes, opening) = match session.as_deref_mut() {
            Some(session) => {
                // A window that is not resizable opens at its own size: the
                // title bar kept on the display is that window's.
                let (min, max) = if options.resizable {
                    (options.min_size, options.max_size)
                } else {
                    let size = Some(opening_size(options));
                    (size, size)
                };
                session.opening(self.attributes.clone(), min, max)
            }
            None => (self.attributes.clone(), None),
        };
        #[cfg(feature = "probe-placement")]
        let creating = Instant::now();
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .map_err(|error| OpenError::Window(Box::new(error)))?,
        );
        probe!("create-window ns={}", creating.elapsed().as_nanos());
        // Hidden still: the frame asked for is set if AppKit gave another,
        // the frame read back seeds the restore frame, and a saved zoom is
        // made now.
        let mut placement = session
            .as_deref_mut()
            .and_then(|session| session.made(&window, opening.as_ref()));
        let scale = window.scale_factor();
        let appearance = SystemAppearance::for_window(&window);
        let wake = WakeSlot::new();
        let (events, events_rx) = create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        let outbox = Rc::new(Outbox::new(events));
        #[cfg(target_os = "macos")]
        let route = Arc::clone(self.host.seam()) as Arc<dyn JobRoute>;
        #[cfg(not(target_os = "macos"))]
        let route: Arc<dyn JobRoute> = Arc::new(kui_host::app::host_seam::NoServices);
        let (sink, calls) = CallsSink::cell(self.proxy.clone(), route);
        let translator = InputTranslator::new(scale);
        let numbers = Rc::new(TextNumbers::default());
        let (ime, ime_tx) = ime_slot(ImeSnapshot::NONE);
        // The text view goes over winit's view before the surface adds its
        // Metal layer, which composites over the text view's layer by its
        // `zPosition`, wherever AppKit later puts that layer.
        let text = TextView::install(
            &window,
            translator.key_notes(),
            Box::new(MainText {
                window: Arc::downgrade(&window),
                calls: Arc::clone(&calls),
                outbox: Rc::clone(&outbox),
                clock: Rc::clone(&self.clock),
                numbers: Rc::clone(&numbers),
                clipboard: self.clipboard.clone(),
            }),
            ime,
        );
        // The view's wake serves both: its callback makes the owed host
        // calls, then takes the latest snapshot. Set before the UI thread
        // starts, so no write goes through the proxy.
        let ime_tx = match &text {
            Some(text) => ime_tx.with_wake(sink.through(text.ime_wake())),
            None => ime_tx,
        };
        // The renderer submits and polls through the device's maintain
        // lock, so the composite onto the drawable is submitted the same
        // way, and every configure runs under it: another window's submit
        // during a configure's wait for the device to go idle fails the
        // configure.
        let access = device_access(&self.shared);
        let (surface_options, renderer) = drawing_options(options);
        let mut surface = WindowSurface::new(
            &self.instance,
            &self.adapter,
            self.shared.device(),
            self.shared.queue(),
            Arc::clone(&window),
            surface_options,
            access,
        )
        .map_err(|error| OpenError::Surface(Box::new(error)))?;
        if text.as_ref().is_some_and(|text| !text.layers_in_order()) {
            tracing::warn!("the window's Metal layer is not its view's top layer");
        }
        let display_target = display_target(&window);
        let max_drawable_px = screen_max_drawable_px(&window, display_target);
        let display = display_target.map(|target| target.display);
        let period = period(&window);
        #[cfg(all(feature = "probe-placement", target_os = "macos"))]
        if crate::probe::on() {
            let now = kui_host::window::placement::window_now(&window);
            probe!(
                "before-show display={:?} scale={scale} period_ns={} frame={} zoomed={}",
                display.as_ref().map(|display| display.id),
                period.as_nanos(),
                now.map_or_else(|| "none".to_owned(), |now| crate::probe::frame(now.frame)),
                now.is_some_and(|now| now.zoomed),
            );
        }
        // The window shows after the loop starts, before its first frame:
        // it gets the view's display link, not a hidden window's grid.
        let source = window_vsync_source(&window, period, Arc::clone(&wake) as _, true);
        let (link, prewarm) = register_link(
            source,
            Arc::clone(&wake),
            options.gpu_prewarm,
            self.shared.queue(),
        );
        let first = viewport(window.inner_size(), scale);
        let mut drawing = Drawing::with_max_size(&self.shared, renderer, first, max_drawable_px);
        glyphs::wire(&mut drawing, &wake);
        let glyphs = (options.config.text.as_ref())
            .and_then(|text| GlyphWorker::start(&self.shared, &text.fonts));
        // Covered until the window server reports it visible: the loop and
        // the core start alike, since no event reports the start.
        let occluded = true;
        // The window's text engine is built and prewarmed here, on the main
        // thread (`Phases::new`), and `make` runs the app's setup, which
        // may use it.
        let restored = session
            .as_deref()
            .map(RunSession::restored_values)
            .unwrap_or_default();
        // The user's locale facts, before the app's setup reads them.
        let facts = self.locale.as_ref().and_then(LiveLocale::opening);
        let locale_sent = facts.as_ref().map_or(0, |facts| facts.seq);
        let mut core = make(
            first,
            &wake,
            options.config.clone(),
            appearance,
            drawing,
            restored,
            facts,
        )
        .with_occluded(occluded)
        .with_max_drawable_px(max_drawable_px)
        .with_background(options.background)
        .with_host_calls(Arc::clone(&calls))
        .with_ime_slot(ime_tx);
        // The values setup wrote go to the session's hand-off now, then
        // each step's from the UI thread.
        if let Some(share) = session.as_deref().and_then(RunSession::remember_share) {
            core = core.with_remembered(share);
        }
        // A background setup chose (the OS scheme's, say) is painted before
        // the window shows, so it never shows its options' colour first.
        if let Some(color) = core.take_setup_background() {
            let _ = surface.set_background(color);
            let target = WindowCalls {
                window: &window,
                clipboard: None,
            };
            HostCallTarget::set_background(&target, color);
        }
        if let Some(report) = core.phases().prewarm_report() {
            tracing::info!(
                styles = report.styles.len(),
                total_us = report.total().as_micros(),
                scan_us = report.scan().as_micros(),
                face_build_us = report.face_build().as_micros(),
                plan_us = report.plan().as_micros(),
                "text engine prewarmed"
            );
        }
        if glyphs.is_some() {
            let queued = glyphs::prewarm(&self.shared, core.phases_mut(), first.scale);
            tracing::info!(queued, "glyphs queued for the raster worker");
        }
        // The core moves to its UI thread next: the main thread is done with
        // the text engine, and the UI thread's first use takes it over.
        core.phases_mut().release_text();
        let takes_app_events = core.takes_app_events();
        let proxy = self.proxy.clone();
        let died = self.proxy.clone();
        let window_loop = make_window_loop(WindowLoopParts {
            core,
            presenter: surface,
            wake,
            events: events_rx,
            link: Box::new(link),
            period,
            occluded,
            display,
            max_drawable_px,
            gpu_prewarm: options.gpu_prewarm,
        })
        .with_activity_flags(appearance.reduce_motion, appearance.low_power);
        let window_loop = match prewarm {
            Some(prewarm) => window_loop.with_prewarm(prewarm),
            None => window_loop,
        };
        // The session's restore is on screen at the first present: one
        // proxy send, once. No session, no hook.
        let window_loop = match &session {
            Some(_) => {
                let first = self.proxy.clone();
                window_loop.with_first_present(move || {
                    let _ = first.send_event(Notice::FirstFrame);
                })
            }
            None => window_loop,
        };
        // The window's setup has run, so the route knows whether the app
        // takes app events: the ones held since launch go down the channel
        // now, before the UI thread starts, so the window handles them
        // before its first frame; later ones at the process executor's
        // passes (a full channel keeps them in the outbox). With no handler
        // they are dropped.
        // A send the closed channel refuses (the loop has ended) is counted
        // and warned of by the outbox.
        let sink = takes_app_events.then(|| {
            let outbox = Rc::clone(&outbox);
            Box::new(move |event| {
                let _ = outbox.send(HostEvent::App(event));
            }) as AppEventSink
        });
        self.host.app_events().ready(sink);
        // The process executor serves the window before its UI thread
        // starts, so the thread's first hand-off finds it (a pass that ran
        // before the add would skip the window; `add` covers that too).
        let close_begun = Rc::new(Cell::new(false));
        #[cfg(target_os = "macos")]
        self.host.add(Rc::new(MainJobs {
            window: Arc::downgrade(&window),
            calls: Arc::clone(&calls),
            clipboard: self.clipboard.clone(),
            close_begun: Rc::clone(&close_begun),
            outbox: Rc::clone(&outbox),
            clock: Rc::clone(&self.clock),
            text: text.clone(),
        }));
        let spawned = window_loop.spawn(UiThread {
            name: format!("kui-ui-{}", u64::from(window.id())),
            on_exit: Some(Box::new(move || {
                let _ = proxy.send_event(Notice::Ended);
            })),
            on_death: Some(Box::new(move || {
                let _ = died.send_event(Notice::Died);
            })),
        });
        let thread = match spawned {
            Ok(thread) => thread,
            Err(error) => {
                #[cfg(target_os = "macos")]
                self.host.remove(calls.id());
                return Err(OpenError::UiThread(error));
            }
        };
        let proxy = self.proxy.clone();
        let preferences = SystemPreferencesObserver::new(move || {
            let _ = proxy.send_event(Notice::SystemPreferences);
        });
        // Before the read below: a change between the two reaches the
        // observer, and a value equal to the read's sends nothing.
        let proxy = self.proxy.clone();
        let scroll_observer = ScrollTrackJumpsObserver::new(move |jumps| {
            let _ = proxy.send_event(Notice::ScrollTrackJumps(jumps));
        });
        // Before the read below, as the observers above. The state is kept
        // as well as posted: winit hands the notice on at the end of its
        // batch, after the key window's loss of key, and each window event
        // reads the state first (`hand_on`).
        let proxy = self.proxy.clone();
        let app_active_seen = Arc::new(AtomicBool::new(true));
        let seen = Arc::clone(&app_active_seen);
        let active_watch = ActiveWatch::install(move |active| {
            seen.store(active, Ordering::Relaxed);
            let _ = proxy.send_event(Notice::AppActive);
        });
        window.set_visible(true);
        window.focus_window();
        probe!("shown");
        if let (Some(session), Some(placement)) = (session.as_deref(), placement.as_mut()) {
            session.shown(&window, placement);
        }
        let mut open = Open {
            translator,
            window,
            outbox,
            thread,
            display: display_target,
            presentation: WindowPresentation::Windowed,
            reduce_motion: appearance.reduce_motion,
            locale_sent,
            low_power: appearance.low_power,
            _preferences: preferences,
            input_preferences: InputPreferences::default(),
            _scroll_observer: scroll_observer,
            app_active: true,
            app_active_seen,
            _active_watch: active_watch,
            scale,
            scale_dropped: false,
            closing: None,
            close_begun,
            calls,
            clipboard: self.clipboard.clone(),
            _glyphs: glyphs,
            text,
            numbers,
            placement,
        };
        // A change between the read above and the observer's registration
        // posted no notification the observer saw: read the flags once more
        // (it sends only on a change).
        open.follow_system_preferences();
        // The input settings as the window opens, the one read of the
        // track-click choice: sent before any input, and only when the OS's
        // differ from the core's own. The observer brings its changes.
        open.follow_input_preferences(InputPreferences::read());
        // An app not active as its window opens (launched in the
        // background, or a launch whose activation lands just after the
        // window shows) tells the window before any input; its watch brings
        // the activation. Off macOS the app is taken as active.
        let active = app_active().unwrap_or(true);
        open.app_active_seen.store(active, Ordering::Relaxed);
        open.follow_app_active(active);
        Ok(open)
    }

    /// The UI thread ended, or the main thread gave up on it: join it or
    /// detach it, let the window go ([`end`]), and exit. The exit's budget
    /// ends where the close's bound does ([`App::exit_by`]).
    fn close(&mut self, event_loop: &ActiveEventLoop, wait: Duration) {
        // The exit has begun: app events from here on are dropped, and the
        // app going to the background no longer nudges the stores' saves
        // (the exit flush saves them; a nudge then would only cost the save
        // thread one more pass).
        self.host.app_events().close();
        self.background = None;
        if let Some(mut open) = self.open.take() {
            // A close that no request began (the UI thread ended or died):
            // the session's last capture, before the window hides.
            if open.closing.is_none()
                && let (Some(session), Some(placement)) = (&mut self.session, &mut open.placement)
            {
                session.before_hide(&open.window, placement);
            }
            let by = open.closing.unwrap_or_else(|| Instant::now() + wait);
            self.exit_by.get_or_insert(by);
            if let Some(text) = &open.text {
                // The input context goes inactive before its view can go:
                // it does not keep its view alive. A close inside the input
                // context's event deactivates it as that event returns,
                // while the view is still on the stack.
                text.shut();
            }
            let Open {
                window,
                thread,
                calls,
                outbox,
                ..
            } = open;
            // A close that no request began (the UI thread ended or died):
            // its panels too, before a detached thread's window hides.
            end_sheets(&self.host, &calls);
            let exit = close_window(thread, window, wait, &mut self.ending, |window: &Window| {
                window.set_visible(false);
            });
            // The UI thread has ended or been let go: what still waits in
            // the outbox is never sent. Counted here, as the text view may
            // keep the outbox past this (for good, if the thread was let go).
            outbox.end();
            // After the UI thread's last hand-off: its job field closes (a
            // thread detached past the bound answers `Closed`), and what it
            // still holds moves to the process queue, whose next pass
            // reaches it; at quit, `exiting`'s stop answers it `Lost`
            // first. A view's request among them whose state went with the
            // window is dropped unrun by the pass that reaches it (B2a's
            // ruling: a request lives as long as its state); one sent for
            // its effect alone runs.
            #[cfg(target_os = "macos")]
            self.host.remove(calls.id());
            #[cfg(not(target_os = "macos"))]
            let _ = calls;
            if exit == UiThreadExit::Panicked && self.result.is_ok() {
                self.result = Err(RunError::Died);
            }
        }
        event_loop.exit();
    }
}

/// Before the window hides (host-seam note §4 (e)): its panels answer
/// `Lost`, then end, so a sheet is never left on a hidden window, nor a
/// requester told "nothing picked" by the end's Cancel. Ending a sheet runs
/// no nested loop, so it may run in winit's handler; a second call finds
/// nothing.
fn end_sheets(host: &ProcessExecutor, calls: &HostCallCell) {
    let ended = host.end_sheets(calls.host_id());
    if ended > 0 {
        tracing::debug!(ended, "the closing window's panels answered Lost and ended");
    }
}

/// [`end`] a window's UI thread, and record in `ending` how it ended
/// ([`Ending::closed`]). Returns how the thread ended.
fn close_window<W>(
    thread: UiThreadHandle,
    window: Arc<W>,
    wait: Duration,
    ending: &mut Ending,
    hide: impl FnOnce(&W),
) -> UiThreadExit {
    let exit = end(thread, window, wait, hide);
    ending.closed(exit);
    exit
}

/// Ask a window's UI thread to end and wait up to `wait` for it, then let
/// the main thread's reference to its window go. Returns how the thread
/// ended.
///
/// The thread's surface holds the window too. An ended thread has dropped
/// its reference, so this one is the last and drops here, on the main
/// thread. A detached thread still holds its own, so the window is hidden
/// with `hide` and this reference is kept for good: the last reference
/// never drops on the UI thread, where winit would wait on the main thread
/// forever (D4).
fn end<W>(
    thread: UiThreadHandle,
    window: Arc<W>,
    wait: Duration,
    hide: impl FnOnce(&W),
) -> UiThreadExit {
    thread.request_shutdown();
    let exit = thread.join_within(wait);
    if exit == UiThreadExit::Detached {
        hide(&window);
        std::mem::forget(window);
    }
    exit
}

/// Whether a scale change from winit is stale: its scale is not the
/// window's now. winit queues one with the scale a window was made at, and
/// the frame the session sets before the window shows can put it on a
/// display of another scale; the runner reads the scale after that set.
/// Dropping the change keeps the scale the window has.
fn stale_scale(scale_factor: f64, now: f64) -> bool {
    (scale_factor - now).abs() > f64::EPSILON
}

/// What the runner does with a window event, past winit's stale scale
/// change ([`stale_scale`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScaleStep {
    /// The event goes to the translator and the loop as winit gives it.
    Forward,
    /// A stale scale change: neither the translator nor the loop sees it, so
    /// the window keeps its scale.
    Drop,
    /// The resize winit sends right after a scale change, from the same
    /// call and sized at that change's scale: after a dropped change it
    /// goes to the loop at the window's own size and scale instead.
    WindowSize,
}

/// The step for one window event. `scale_change` is a scale change's
/// scale, `resize` whether the event is a resize, `now` reads the
/// window's scale (for a scale change only), and `dropped` carries a
/// dropped change to the next event, which clears it.
fn scale_step(
    scale_change: Option<f64>,
    resize: bool,
    now: impl FnOnce() -> f64,
    dropped: &mut bool,
) -> ScaleStep {
    let after_dropped = std::mem::take(dropped);
    if let Some(scale) = scale_change
        && stale_scale(scale, now())
    {
        *dropped = true;
        return ScaleStep::Drop;
    }
    if resize && after_dropped {
        ScaleStep::WindowSize
    } else {
        ScaleStep::Forward
    }
}

/// The input `event` stands for, past its `step`: nothing for a dropped scale
/// change, which the translator never sees. It takes its scale from the
/// changes it sees, so it keeps the one the loop has.
fn translated(
    step: ScaleStep,
    translator: &mut InputTranslator,
    event: &WindowEvent,
    clock: &mut EventClock,
) -> Translated {
    match step {
        ScaleStep::Drop => Translated::default(),
        ScaleStep::Forward | ScaleStep::WindowSize => translator.translate(event, clock),
    }
}

/// A window's geometry from its content size in points and its scale.
fn points_geometry(size: LogicalSize<f64>, scale: f64) -> WindowGeometry {
    WindowGeometry::new(Size::new(size.width as f32, size.height as f32), scale)
}

/// The host event for a winit event that is the window's occlusion, size
/// or scale; `None` for any other. `scale` is the window's scale as winit
/// last reported it, and a scale change updates it. `points` reads the
/// content's size in points now: a scale change keeps it.
///
/// winit's redraw request is not forwarded: on macOS it comes from the
/// view's draw at the first show and at each resize step, where the
/// loop's own frame (the un-occlusion's, the resize's) already presents,
/// so it would only add a present of the same pixels.
fn host_event(
    event: &WindowEvent,
    scale: &mut f64,
    points: impl FnOnce() -> LogicalSize<f64>,
) -> Option<HostEvent> {
    match *event {
        WindowEvent::Occluded(occluded) => Some(HostEvent::Occluded { occluded }),
        WindowEvent::Resized(size) => Some(HostEvent::Resized {
            geometry: geometry(size, *scale),
        }),
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
            *scale = scale_factor;
            Some(HostEvent::ScaleFactorChanged {
                geometry: points_geometry(points(), scale_factor),
            })
        }
        WindowEvent::ThemeChanged(theme) => Some(HostEvent::ThemeChanged {
            scheme: SystemColorScheme::from(theme),
        }),
        _ => None,
    }
}

/// Start ending the run, once: mark `begun` (from then on the window takes
/// no new sheet: `MainWindow::closing`), take what the window shows with
/// `capture` (the session's last placement), then hide it with `hide`,
/// ask its UI thread to end, and set `closing` to the instant the main
/// thread gives up waiting for it, [`UI_THREAD_EXIT_TIMEOUT`] after
/// `now()`. The UI thread's exit notice then ends the run, or
/// `about_to_wait` does at that instant. Whether this call started it: a
/// close or a quit asked again while the run is ending changes nothing and
/// reads no clock.
fn begin_close<W: ?Sized>(
    closing: &mut Option<Instant>,
    begun: &Cell<bool>,
    thread: &UiThreadHandle,
    window: &W,
    capture: impl FnOnce(&W),
    hide: impl FnOnce(&W),
    now: impl FnOnce() -> Instant,
) -> bool {
    if closing.is_some() {
        return false;
    }
    begun.set(true);
    capture(window);
    hide(window);
    thread.request_shutdown();
    *closing = Some(now() + UI_THREAD_EXIT_TIMEOUT);
    true
}

impl Open {
    /// The close button, the menu's Quit or the OS's quit request: end the
    /// run ([`begin_close`]). The window takes no new sheet from here on
    /// (`close_begun`, set before the hide), even while the app is hidden.
    /// The session's last capture is taken first, before the hide
    /// (design 1.12 §3.7).
    fn request_close(&mut self, session: Option<&mut RunSession>) {
        let Self {
            closing,
            close_begun,
            thread,
            window,
            placement,
            ..
        } = self;
        begin_close(
            closing,
            close_begun,
            thread,
            &**window,
            |window: &Window| {
                if let (Some(session), Some(placement)) = (session, placement.as_mut()) {
                    session.before_hide(window, placement);
                }
            },
            |window: &Window| window.set_visible(false),
            Instant::now,
        );
    }

    /// Make the host calls the window owes, if any, then let the text view
    /// take the UI thread's latest snapshot (one atomic load with none new),
    /// and send on the events the outbox holds.
    fn make_calls(&self) {
        let target = WindowCalls {
            window: &self.window,
            clipboard: self.clipboard.as_deref(),
        };
        make_owed_host_calls([(&*self.calls, &target)]);
        if let Some(text) = &self.text {
            text.sync();
        }
        self.outbox.flush();
    }

    /// The step for `event` ([`scale_step`]): asked once for each window
    /// event, before the translator and [`Self::forward`] read it.
    fn scale_step(&mut self, event: &WindowEvent) -> ScaleStep {
        let scale_change = match *event {
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => Some(scale_factor),
            _ => None,
        };
        let window = &self.window;
        let step = scale_step(
            scale_change,
            matches!(event, WindowEvent::Resized(_)),
            || window.scale_factor(),
            &mut self.scale_dropped,
        );
        if step == ScaleStep::Drop {
            probe!(
                "scale-change dropped scale={} now={}",
                scale_change.unwrap_or_default(),
                self.window.scale_factor()
            );
        }
        step
    }

    /// Send the host events a winit event that is not input stands for,
    /// past its `step`.
    fn forward(&mut self, event: &WindowEvent, step: ScaleStep) {
        match event {
            // A move into full screen reaches the loop before its sizes.
            WindowEvent::Resized(_) => self.follow_presentation(),
            // A display the window could not read when hidden, or one that
            // changed under a still window, is read again here.
            WindowEvent::Moved(_)
            | WindowEvent::Occluded(false)
            | WindowEvent::ScaleFactorChanged { .. } => self.follow_display(),
            _ => {}
        }
        // The characters' screen rects move with the window, under a
        // snapshot that has not changed.
        if matches!(
            event,
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. }
        ) && let Some(text) = &self.text
        {
            text.window_moved();
        }
        let window = &self.window;
        // Both reads are the window's own, taken together.
        let points = || window.inner_size().to_logical(window.scale_factor());
        let host = match step {
            ScaleStep::Drop => return,
            ScaleStep::WindowSize => {
                let size = points();
                probe!(
                    "resize after a dropped scale change: points={}x{} scale={}",
                    size.width,
                    size.height,
                    self.scale
                );
                Some(HostEvent::Resized {
                    geometry: points_geometry(size, self.scale),
                })
            }
            ScaleStep::Forward => host_event(event, &mut self.scale, points),
        };
        if let Some(host) = host {
            self.send(host);
        }
    }

    /// Give the loop `DisplayChanged` whenever the display, its rate/kind, or
    /// its maximum drawable pixel size changed (R4 ask 2).
    fn follow_display(&mut self) {
        if let Some(event) = DisplayTarget::update(&mut self.display, display_target(&self.window))
        {
            self.send(event);
        }
    }

    /// Tell the loop when the window entered or left full screen.
    fn follow_presentation(&mut self) {
        let now = presentation(&self.window);
        if now != self.presentation {
            self.presentation = now;
            self.send(HostEvent::PresentationChanged { presentation: now });
        }
    }

    /// Read the OS Reduce Motion and Low Power Mode flags on a
    /// `Notice::SystemPreferences` and give the loop
    /// `SystemPreferencesChanged` when either changed (`F-219`): no cost on
    /// any frame. The flags kept change only when the channel took the
    /// event, so a refusal is sent again on the next notification.
    fn follow_system_preferences(&mut self) {
        let (reduce_motion, low_power) = (system_reduce_motion(), system_low_power());
        let (mut last_reduce, mut last_low) = (self.reduce_motion, self.low_power);
        if sync_system_preferences(
            &mut last_reduce,
            &mut last_low,
            reduce_motion,
            low_power,
            |event| self.send(event),
        ) {
            self.reduce_motion = last_reduce;
            self.low_power = last_low;
        }
    }

    /// Give the loop `LocaleChanged` with `newest`, the locale route's
    /// newest facts, on a `Notice::LocaleRead`, unless the loop already has
    /// them or newer: the number kept moves only when the channel took the
    /// event, so a refusal is sent again on the next notice. Only a closed
    /// channel refuses it; a full one keeps it in order.
    fn follow_locale(&mut self, newest: LocaleFacts) {
        let mut sent = self.locale_sent;
        if sync_locale(&mut sent, newest, |event| self.send(event)) {
            self.locale_sent = sent;
        }
    }

    /// Give the loop `InputPreferencesChanged` when `now`, the OS input
    /// settings, differ from the last it took (F-928): all of them read as
    /// the window opens, the track-click choice as its observer reports a
    /// change (F-978), Full Keyboard Access read alone after a Tab's first
    /// key-down ([`tab_down`]); on the main thread, never on a frame or
    /// ahead of a press. Only a closed channel (the window ending) refuses
    /// the event; a full one keeps it in order.
    fn follow_input_preferences(&mut self, now: InputPreferences) {
        let mut last = self.input_preferences;
        if sync_input_preferences(&mut last, now, |event| self.send(event)) {
            self.input_preferences = last;
        }
    }

    /// Give the loop `AppActiveChanged` when `active` differs from what it
    /// last took: on the main thread, as the window opens and at each of
    /// the app's resign and become-active notifications.
    fn follow_app_active(&mut self, active: bool) {
        let mut last = self.app_active;
        if sync_app_active(&mut last, active, |event| self.send(event)) {
            self.app_active = last;
        }
    }

    /// Send `event` to the loop ([`Outbox::send`]); whether it reaches the
    /// loop, sent or waiting. A full channel (the loop drains 64 per
    /// iteration, so one a UI thread stopped draining) refuses an event that
    /// finds no pointer move to replace, or, for one that coalesces, none of
    /// its kind. A text input the translator made is numbered here.
    fn send(&self, mut event: HostEvent) -> bool {
        if let HostEvent::Input(InputEvent::Text { entry, .. }) = &mut event
            && *entry == TextEntry::UNNUMBERED
        {
            *entry = self.numbers.next_alone();
        }
        self.outbox.send(event)
    }
}

/// Send `LocaleChanged(newest)` through `send` when `newest` is past the
/// last facts taken (`last_sent`, by number), and keep its number only when
/// `send` took it. Whether it sent one that was taken.
fn sync_locale(
    last_sent: &mut u64,
    newest: LocaleFacts,
    send: impl FnOnce(HostEvent) -> bool,
) -> bool {
    if newest.seq <= *last_sent {
        return false;
    }
    let seq = newest.seq;
    let taken = send(HostEvent::LocaleChanged(newest));
    if taken {
        *last_sent = seq;
    }
    taken
}

/// Send `SystemPreferencesChanged` through `send` when either flag differs
/// from the last one taken (`last_*`), and keep the new flags only when
/// `send` took it. Whether it sent one that was taken.
fn sync_system_preferences(
    last_reduce_motion: &mut bool,
    last_low_power: &mut bool,
    reduce_motion: bool,
    low_power: bool,
    send: impl FnOnce(HostEvent) -> bool,
) -> bool {
    if reduce_motion == *last_reduce_motion && low_power == *last_low_power {
        return false;
    }
    let taken = send(HostEvent::SystemPreferencesChanged {
        reduce_motion,
        low_power,
    });
    if taken {
        *last_reduce_motion = reduce_motion;
        *last_low_power = low_power;
    }
    taken
}

/// Whether the window reads Full Keyboard Access again once `event` is
/// sent: at a Tab's first key-down, as Control-F7 turns it on or off with
/// the window key (B-pop2). Nothing else reads the OS input settings at an
/// event: the track-click choice comes by its observer (F-978).
fn reads_keyboard_access(event: &WindowEvent) -> bool {
    matches!(event, WindowEvent::KeyboardInput { event, .. }
        if tab_down(event.state, event.repeat, &event.logical_key))
}

/// The OS input settings with the track-click choice its observer reported
/// (`jumps`), the rest as the loop last took them (F-978).
const fn with_scroll_track_jumps(last: InputPreferences, jumps: bool) -> InputPreferences {
    InputPreferences {
        scroll_track_jumps: jumps,
        ..last
    }
}

/// Whether a key event is a Tab's first key-down: pressed, not a
/// `repeat`, of `key`.
fn tab_down(state: winit::event::ElementState, repeat: bool, key: &winit::keyboard::Key) -> bool {
    use winit::keyboard::{Key, NamedKey};
    state.is_pressed() && !repeat && *key == Key::Named(NamedKey::Tab)
}

/// Send `InputPreferencesChanged` through `send` when `now` differs from
/// `last`, the settings last taken, and keep `now` only when `send` took
/// it, so a read after a refusal compares with what the loop has. Whether
/// it sent one that was taken.
fn sync_input_preferences(
    last: &mut InputPreferences,
    now: InputPreferences,
    send: impl FnOnce(HostEvent) -> bool,
) -> bool {
    if now == *last {
        return false;
    }
    let taken = send(HostEvent::InputPreferencesChanged(now));
    if taken {
        *last = now;
    }
    taken
}

/// Hand `inputs`, one window event's, on through `send`, after the app's
/// state as its watch last saw it (`seen`) when it differs from `last`,
/// the state the loop last took (F-1085). As another app activates,
/// AppKit sends the key window's loss of key after its will-resign, which
/// the watch sees at once, and before the notice the watch posts, which
/// winit hands on at the end of its batch: so the window takes the resign
/// before the blur, and the notice then changes nothing. Any other event
/// of the batch after a change also finds the new state (kui-host's
/// `app::background` has the order). Per window event, one load and one
/// compare on the main thread.
fn hand_on(
    seen: &AtomicBool,
    last: &mut bool,
    inputs: impl IntoIterator<Item = HostEvent>,
    mut send: impl FnMut(HostEvent) -> bool,
) {
    sync_app_active(last, seen.load(Ordering::Relaxed), &mut send);
    for input in inputs {
        send(input);
    }
}

/// Send `AppActiveChanged` through `send` when `now` differs from `last`,
/// the state last taken, and keep `now` only when `send` took it. Whether
/// it sent one that was taken.
fn sync_app_active(last: &mut bool, now: bool, send: impl FnOnce(HostEvent) -> bool) -> bool {
    if now == *last {
        return false;
    }
    let taken = send(HostEvent::AppActiveChanged { active: now });
    if taken {
        *last = now;
    }
    taken
}

impl ApplicationHandler<Notice> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        // The window opens once: a later resume finds `make` taken.
        let Some(make) = self.make.take() else {
            return;
        };
        // The app has finished launching by the first resume: the bar's
        // Quit, and the OS's quit request, end the loop from here on.
        let proxy = self.proxy.clone();
        let quit = QuitRequests::install(move |kind| {
            // An event loop that has exited ignores it.
            let _ = proxy.send_event(Notice::Quit(quit_reason(kind)));
        });
        self.menu = quit.map(|quit| MenuBar::install(self.options.config.menu_bar, quit));
        if self.menu.is_none() && cfg!(target_os = "macos") {
            tracing::warn!(
                "quit requests not installed (another set is live): no menu bar, and a logout \
                 will end the process inside `run`"
            );
        }
        let mut session = self.session.take();
        let opened = self.open(event_loop, make, session.as_mut());
        self.session = session;
        match opened {
            Ok(open) => self.open = Some(open),
            Err(error) => {
                self.result = Err(RunError::Open(error));
                self.ending.not_opened();
                event_loop.exit();
            }
        }
    }

    fn new_events(&mut self, _: &ActiveEventLoop, _: StartCause) {
        if let Some(open) = &self.open {
            open.make_calls();
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Self {
            open,
            clock,
            ending,
            host,
            session,
            ..
        } = self;
        let Some(open) = open else {
            return;
        };
        open.make_calls();
        #[cfg(feature = "probe-placement")]
        crate::probe::window_event(&event);
        if let WindowEvent::Focused(focused) = &event
            && kui_host::app::host_seam::sheet_key_trace_on()
        {
            kui_host::app::host_seam::sheet_key_trace(format_args!(
                "focused={focused} window={}",
                open.calls.host_id()
            ));
        }
        // A Tab reads Full Keyboard Access after it is sent (B-pop2).
        let keyboard_access = reads_keyboard_access(&event);
        // A stale scale change reaches neither the translator nor the loop:
        // the two keep one scale.
        let step = open.scale_step(&event);
        // The translator first, while the OS event is current: it stamps
        // the input and keeps the modifiers, the cursor and the scale.
        let translated = translated(step, &mut open.translator, &event, &mut clock.borrow_mut());
        let window = open.calls.host_id();
        let inputs = translated.into_iter().map(|mut input| {
            // A loss of key to the window's own sheet: the host's table
            // knows it, the translator does not.
            host.tag_focus_loss(window, &mut input);
            input
        });
        // The app's state first, as its watch saw it (F-1085).
        let mut last = open.app_active;
        hand_on(&open.app_active_seen, &mut last, inputs, |event| {
            open.send(event)
        });
        open.app_active = last;
        if keyboard_access {
            let now = open.input_preferences.reread_full_keyboard_access();
            open.follow_input_preferences(now);
        }
        if let (WindowEvent::Focused(focused), Some(text)) = (&event, &open.text) {
            text.focus_changed(*focused);
        }
        // Being covered starts the stores' pending saves now (design 1.12
        // §3.5); the app going to the background does too, from its own
        // notifications (`App::background`).
        if crate::persist::saves_soon(&event) {
            probe!("save-soon cause={event:?}");
            crate::persist::save_soon();
        }
        open.forward(&event, step);
        if matches!(event, WindowEvent::Occluded(false))
            && let Some(live) = &self.locale
        {
            live.shown_again();
        }
        // The session reads the frame once, at the turn's end.
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
        ) && let Some(placement) = &mut open.placement
        {
            placement.frame_changed();
        }
        // The close button asks (`CloseRequested`); a window closed without
        // asking (`-[NSWindow close]`, by AppleScript or accessibility) is
        // only `Destroyed`. Either ends the run.
        if matches!(event, WindowEvent::CloseRequested | WindowEvent::Destroyed) {
            ending.record(ExitReason::WindowClosed);
            host.app_events().close();
            end_sheets(host, &open.calls);
            open.request_close(session.as_mut());
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(open) = &mut self.open else {
            return;
        };
        // The move out of full screen ends after its last resize: read
        // winit's state on each wake while the window is full screen.
        if open.presentation == WindowPresentation::Fullscreen {
            open.follow_presentation();
        }
        // The session's turn: its notifications, a saved full screen's
        // entry, and a capture when the frame moved (design 1.12 §3.7).
        let session_wake = match (&mut self.session, &mut open.placement) {
            (Some(session), Some(placement)) if open.closing.is_none() => {
                session.turn(&open.window, placement)
            }
            _ => None,
        };
        // Events waiting in the outbox are sent at the next turn.
        let waits = open.outbox.waits();
        if open.closing.is_none() && !waits {
            event_loop.set_control_flow(session_wake.map_or(WinitFlow::Wait, WinitFlow::WaitUntil));
            return;
        }
        let now = Instant::now();
        let retry = waits.then(|| now + OUTBOX_RETRY);
        match open.closing {
            Some(at) if now >= at => self.close(event_loop, Duration::ZERO),
            closing => match closing.into_iter().chain(retry).chain(session_wake).min() {
                Some(at) => event_loop.set_control_flow(WinitFlow::WaitUntil(at)),
                None => event_loop.set_control_flow(WinitFlow::Wait),
            },
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, notice: Notice) {
        match notice {
            Notice::Calls => {
                if let Some(open) = &self.open {
                    open.make_calls();
                }
            }
            Notice::SystemPreferences => {
                if let Some(open) = &mut self.open {
                    open.follow_system_preferences();
                }
            }
            // Ignored once the close has begun, as the window is going.
            Notice::AppActive => {
                if let Some(open) = self.open.as_mut().filter(|open| open.closing.is_none()) {
                    let active = open.app_active_seen.load(Ordering::Relaxed);
                    open.follow_app_active(active);
                }
            }
            // Ignored once the close has begun, as the window is going.
            Notice::LocaleRead => {
                if let (Some(live), Some(open)) = (&self.locale, &mut self.open)
                    && open.closing.is_none()
                    && let Some(newest) = live.route.newest()
                {
                    open.follow_locale(newest);
                }
            }
            // Ignored once the close has begun, as the window is going.
            Notice::ScrollTrackJumps(jumps) => {
                if let Some(open) = self.open.as_mut().filter(|open| open.closing.is_none()) {
                    let now = with_scroll_track_jumps(open.input_preferences, jumps);
                    open.follow_input_preferences(now);
                }
            }
            // Ignored once the close has begun.
            Notice::FirstFrame => {
                #[cfg(feature = "probe-placement")]
                if let Some(open) = &self.open {
                    crate::probe::set_first_frame();
                    probe!(
                        "first-frame display={:?} scale={} closing={}",
                        display_target(&open.window).map(|target| target.display.id),
                        open.window.scale_factor(),
                        open.closing.is_some(),
                    );
                }
                if let (Some(session), Some(open)) = (&mut self.session, &mut self.open)
                    && open.closing.is_none()
                {
                    session.first_frame(&open.window, open.placement.as_mut());
                }
            }
            Notice::Quit(reason) => {
                probe!("quit reason={reason:?}");
                self.ending.record(reason);
                self.host.app_events().close();
                match &mut self.open {
                    Some(open) => {
                        end_sheets(&self.host, &open.calls);
                        open.request_close(self.session.as_mut());
                    }
                    None => event_loop.exit(),
                }
            }
            Notice::Ended | Notice::Died => {
                if notice == Notice::Died {
                    self.result = Err(RunError::Died);
                    self.ending.record(ExitReason::Died);
                }
                // The thread has ended (its notice is its last act), so the
                // join waits at most for the notice to return.
                self.close(event_loop, UI_THREAD_EXIT_TIMEOUT);
            }
        }
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // Read before `close`, which sets the flag: a loop KUI did not end
        // is AppKit's `terminate:`, which closed the window first.
        let terminating = self.ending.loop_ends(event_loop.exiting());
        // A quit can no longer be asked for: from here one Ctrl-C ends the
        // process, so a single Ctrl-C ends an exit that hangs; a first
        // SIGTERM is absorbed (a supervisor's grace period).
        if let Some(signals) = &self.signals {
            signals.arm();
        }
        // The loop ends after a close (nothing is left to do), or because
        // code outside KUI called AppKit's `terminate:`, which ends the
        // process after this: end the window first (its close handlers
        // run, within the bound), then the run's last steps: the main
        // thread's queue stops, the app's exit hook runs with the worker
        // still up, and the worker drains, within what the close left of
        // the exit's one budget.
        self.close(event_loop, UI_THREAD_EXIT_TIMEOUT);
        // The session's marker: removed, or kept when the launch died
        // while restoring; the run's flush below saves the placement.
        if let Some(session) = &self.session {
            let died = self.ending.reason == Some(ExitReason::Died);
            probe!(
                "exiting reason={:?} clean={} died={died}",
                self.ending.reason,
                self.ending.clean
            );
            session.at_exit(self.ending.clean && !died);
        }
        let left = drain_budget(self.exit_by, Instant::now());
        end_run_with_session(
            self.session.as_ref(),
            &self.host,
            self.exit.take(),
            self.ending,
            left,
            terminating,
        );
    }
}

/// [`end_run`], then the session's last look at its launch marker
/// ([`RunSession::after_exit_flush`]), which comes after the run's flush,
/// also when the exit hook panicked: that panic goes on after the look.
fn end_run_with_session(
    session: Option<&RunSession>,
    host: &ProcessExecutor,
    hook: Option<ExitHook>,
    ending: Ending,
    left: Duration,
    terminating: bool,
) {
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        end_run(host, hook, ending, left, terminating);
    }));
    if let Some(session) = session {
        session.after_exit_flush();
    }
    if let Err(panic) = ended {
        std::panic::resume_unwind(panic);
    }
}

/// The window's link, and its GPU pre-warm when it has one (F-841): a hook
/// on the link that wakes the GPU just before each paced frame, when the
/// window asks for it ([`GpuPrewarm::On`]) and the queue is Metal.
fn register_link(
    source: Box<dyn kui_frame::VsyncSource>,
    wake: Arc<WakeSlot>,
    gpu_prewarm: GpuPrewarm,
    queue: &wgpu::Queue,
) -> (LinkHandle, Option<WindowPrewarm>) {
    #[cfg(target_os = "macos")]
    if gpu_prewarm == GpuPrewarm::On
        && let Some((prewarm, hook)) = kui_host::graphics::prewarm::metal_prewarm(
            queue,
            kui_host::graphics::prewarm::PrewarmWork::Fill,
        )
    {
        let link = LinkThread::global().register_with_hook(source, wake, hook);
        return (link, Some(prewarm));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (gpu_prewarm, queue);
    (LinkThread::global().register(source, wake), None)
}

/// Build `WindowLoop` from `parts`, handing any timings hub attached via
/// [`CoreWindow::attach_timings`] to [`WindowLoop::with_timings`].
fn make_window_loop<P>(parts: WindowLoopParts<CoreWindow, P>) -> WindowLoop<CoreWindow, P>
where
    P: Present,
    CoreWindow: UiCore<P::Target>,
{
    #[cfg(feature = "metrics")]
    let mut parts = parts;
    #[cfg(feature = "metrics")]
    let timings = parts.core.take_timings();
    let window_loop = WindowLoop::new(parts);
    #[cfg(feature = "metrics")]
    let window_loop = match timings {
        Some(timings) => window_loop.with_timings(timings),
        None => window_loop,
    };
    window_loop
}

/// The renderer a window of `options` opens with: its capacities raised
/// to hold its phases' nodes and rows, clearing to its background
/// ([`clear_colour`]).
fn renderer(options: &WindowOptions) -> WindowConfig {
    let base = WindowConfig {
        clear_slot: options.clear_slot,
        ..options
            .capacity
            .window_config(clear_colour(options.background))
    };
    renderer_config(&options.config, base)
}

#[cfg(all(test, feature = "session"))]
mod exit_flush_tests;

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::mpsc;
    use std::thread::{self, ThreadId};

    use kui_host::event::WindowEventRx;
    use kui_host::input::{EventTimestamp, Key, KeyboardEvent, Modifiers, NamedKey, PhysicalKey};
    use kui_types::{Menu, TextCommand};

    use super::*;

    /// Stands in for the window: reports the thread it dropped on.
    struct DropProbe(mpsc::Sender<ThreadId>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            let _ = self.0.send(thread::current().id());
        }
    }

    /// A UI thread that holds `window`, as its surface does, until
    /// `release` closes, drops it, and then reports on `done`.
    fn holding(
        window: &Arc<DropProbe>,
        release: mpsc::Receiver<()>,
        done: mpsc::Sender<()>,
    ) -> UiThreadHandle {
        let held = Arc::clone(window);
        UiThread {
            name: "kui-ui-runner-test".to_owned(),
            on_exit: None,
            on_death: None,
        }
        .spawn_with(WakeSlot::new(), move || {
            let _ = release.recv();
            drop(held);
            let _ = done.send(());
        })
        .expect("spawn")
    }

    /// A window's renderer holds a segment for each of its nodes and a row
    /// for each of its rows and origin rows (kui-render drops rows past
    /// its `max_rows`), above the renderer's defaults.
    #[test]
    fn a_window_s_renderer_holds_its_phases() {
        let options = WindowOptions::default();
        let config = options.config.clone();
        let renderer = renderer(&options);
        assert!(renderer.max_segments as usize >= config.nodes);
        assert!(renderer.max_rows as usize >= config.rows + config.nodes);
        assert!(
            renderer.max_rows > options.capacity.max_rows,
            "the defaults are raised"
        );
    }

    /// The capacities are kui-render's defaults, and a window's renderer
    /// clears to its background whatever they are: no option names the
    /// clear colour.
    #[test]
    fn the_capacities_are_kui_render_s_and_the_clear_is_the_background() {
        let default = WindowConfig::default();
        let config = RendererCapacity::default().window_config(default.clear);
        assert_eq!(config, default, "kui-render's defaults, field for field");
        let background = Color::rgb(30, 60, 90);
        let options = WindowOptions {
            background,
            ..WindowOptions::default()
        };
        assert_eq!(renderer(&options).clear, clear_colour(background));
        // The control: another background clears to another colour.
        let other = WindowOptions {
            background: Color::rgb(90, 60, 30),
            ..WindowOptions::default()
        };
        assert_ne!(renderer(&other).clear, renderer(&options).clear);
    }

    /// Each error with a cause keeps it as its source, so a caller can
    /// walk to winit's or the OS's error; only `Died` has none.
    #[test]
    fn run_errors_keep_their_sources() {
        use std::error::Error as _;

        let io = || std::io::Error::other("no thread");
        let source = |error: &RunError| error.source().map(ToString::to_string);
        let no_adapter = RunError::NoAdapter(NoAdapter::NotFound("none".to_owned()));
        assert_eq!(source(&no_adapter), Some("NO GPU ADAPTER: none".to_owned()));
        let event_loop = RunError::EventLoop(Box::new(io()));
        assert_eq!(source(&event_loop), Some("no thread".to_owned()));
        assert!(source(&RunError::Died).is_none(), "a panic has no source");
        let limits = RunError::SizeLimits {
            min: Some(Size::new(10.0, 10.0)),
            max: None,
        };
        assert!(source(&limits).is_none(), "the options' own fault");
        assert_eq!(
            limits.to_string(),
            "the window's size limits cannot hold: minimum 10 x 10, maximum none"
        );
        let not_vsynced = kui_host::graphics::SurfaceError::NotVsynced(None);
        let surface_cause = not_vsynced.to_string();
        for (open, cause) in [
            (OpenError::Window(Box::new(io())), "no thread"),
            (OpenError::Surface(Box::new(not_vsynced)), &*surface_cause),
            (OpenError::UiThread(io()), "no thread"),
        ] {
            assert_eq!(
                open.source().map(ToString::to_string).as_deref(),
                Some(cause)
            );
            let run = RunError::Open(open);
            let chained = run.source().and_then(std::error::Error::source);
            assert_eq!(
                chained.map(ToString::to_string).as_deref(),
                Some(cause),
                "{run}"
            );
        }
    }

    /// The view's inputs continue its composition from the input that
    /// started it; the translator's, part of none, leave it going; a fresh
    /// one starts the next.
    #[test]
    fn text_numbers_follow_the_views_composition() {
        let numbers = TextNumbers::default();
        let entry = |seq, comp_start| TextEntry { seq, comp_start };
        assert_eq!(numbers.next(true), entry(1, 1), "nothing to continue");
        assert_eq!(numbers.next(false), entry(2, 2));
        assert_eq!(numbers.next(true), entry(3, 2));
        assert_eq!(numbers.next_alone(), entry(4, 4));
        assert_eq!(numbers.next(true), entry(5, 2));
        assert_eq!(numbers.next(false), entry(6, 6));
        assert_eq!(numbers.next(true), entry(7, 6));
        let command = TextInputEvent::Command(TextCommand::SelectAll);
        assert_eq!(
            numbers.entry(&command, false),
            entry(8, 8),
            "a command outside a key"
        );
        let unmark = TextInputEvent::Unmark;
        assert_eq!(
            numbers.entry(&unmark, true),
            entry(9, 6),
            "the composition goes on"
        );
    }

    /// A channel full of fillers, and the number it took.
    fn full_channel() -> (WindowEventTx, WindowEventRx, usize) {
        let (events, rx) = create_window_channel(WakeSlot::new() as Arc<dyn QueueWaker>);
        let mut room = 0;
        while events.send(HostEvent::Occluded { occluded: false }).is_ok() {
            room += 1;
        }
        (events, rx, room)
    }

    /// What the UI thread receives after the fillers, once the outbox has
    /// sent everything, one filler taken at a time to make room.
    fn received(outbox: &Outbox, rx: &mut WindowEventRx, room: usize) -> Vec<String> {
        let mut got = Vec::new();
        while outbox.flush() {
            got.push(rx.try_recv().expect("a filler or a sent event"));
        }
        while let Ok(event) = rx.try_recv() {
            got.push(event);
        }
        got.split_off(room).iter().map(kind).collect()
    }

    fn kind(event: &HostEvent) -> String {
        match event {
            HostEvent::Input(InputEvent::Text { entry, .. }) => format!("text {}", entry.seq),
            HostEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed { key, .. },
                ..
            }) => format!("press {key:?}"),
            HostEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Released { key, .. },
                ..
            }) => format!("release {key:?}"),
            HostEvent::Input(InputEvent::MouseMoved { x, .. }) => format!("move {x}"),
            HostEvent::Input(InputEvent::Command { command, .. }) => format!("command {command:?}"),
            HostEvent::Input(InputEvent::MenuTook { .. }) => "menu took".to_owned(),
            HostEvent::Occluded { occluded } => format!("occluded {occluded}"),
            _ => "other".to_owned(),
        }
    }

    fn now() -> EventTimestamp {
        let at = Instant::now();
        EventTimestamp::new(at, at, 0)
    }

    fn pointer_move(x: f32) -> HostEvent {
        HostEvent::Input(InputEvent::MouseMoved {
            x,
            y: 0.0,
            timestamp: now(),
        })
    }

    fn press(key: Key) -> HostEvent {
        HostEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key,
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::empty(),
                repeat: false,
                text: None,
                command: None,
            },
            timestamp: now(),
        })
    }

    fn release(key: Key) -> HostEvent {
        HostEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Released {
                key,
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::empty(),
            },
            timestamp: now(),
        })
    }

    /// A fresh insert of "a", numbered `seq`.
    fn text(seq: u64) -> HostEvent {
        HostEvent::Input(InputEvent::Text {
            input: TextInputEvent::Insert {
                text: "a".into(),
                replace: None,
            },
            entry: TextEntry {
                seq,
                comp_start: seq,
            },
            typed: None,
            timestamp: now(),
        })
    }

    /// A menu's command from the text view.
    fn command(command: Command) -> HostEvent {
        HostEvent::Input(InputEvent::Command {
            command,
            text: String::new(),
            seen: 0,
            repeat: false,
            timestamp: now(),
        })
    }

    /// The host's loss of key (a window's sheet left with key away from it
    /// and the window) goes down the window's channel as `Elsewhere`,
    /// behind the loss of key the window heard as its sheet took key: a
    /// full channel keeps it waiting there, not dropped. It is stamped at
    /// its receipt, never before the stamp ahead of it.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_hosts_loss_of_key_waits_behind_the_input() {
        use kui_host::input::FocusLossCause;
        let (events, mut rx, room) = full_channel();
        let (calls, _) = HostCallCell::counting(HostWindowId::next());
        let clock = Rc::new(RefCell::new(EventClock::new()));
        let jobs = MainJobs {
            window: Weak::new(),
            calls,
            clipboard: None,
            close_begun: Rc::new(Cell::new(false)),
            outbox: Rc::new(Outbox::new(events)),
            clock: Rc::clone(&clock),
            text: None,
        };
        let timestamp = clock.borrow_mut().receipt();
        let heard = HostEvent::Input(InputEvent::WindowFocusLost {
            cause: FocusLossCause::OwnSheet,
            timestamp,
        });
        assert!(jobs.outbox.send(heard), "refused, it waits");
        jobs.send_focus_lost();
        let mut got = Vec::new();
        while jobs.outbox.flush() {
            got.push(rx.try_recv().expect("a filler or a sent event"));
        }
        while let Ok(event) = rx.try_recv() {
            got.push(event);
        }
        let got = got.split_off(room);
        let [
            HostEvent::Input(InputEvent::WindowFocusLost {
                cause: FocusLossCause::OwnSheet,
                timestamp: first,
            }),
            HostEvent::Input(InputEvent::WindowFocusLost {
                cause: FocusLossCause::Elsewhere,
                timestamp: sent,
            }),
        ] = got.as_slice()
        else {
            panic!("the heard loss, then the sent one: {got:?}");
        };
        assert_eq!(sent.instant, sent.received, "stamped at its receipt");
        assert!(sent.instant >= first.instant, "never before the one ahead");
    }

    /// The pointer loss after a window drag AppKit took goes down the
    /// window's channel behind the input before it (the press the drag
    /// began with), a full channel keeping it waiting there, stamped at its
    /// receipt and never before the stamp ahead of it.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_drags_pointer_loss_waits_behind_the_input() {
        let (events, mut rx, room) = full_channel();
        let (calls, _) = HostCallCell::counting(HostWindowId::next());
        let clock = Rc::new(RefCell::new(EventClock::new()));
        let jobs = MainJobs {
            window: Weak::new(),
            calls,
            clipboard: None,
            close_begun: Rc::new(Cell::new(false)),
            outbox: Rc::new(Outbox::new(events)),
            clock: Rc::clone(&clock),
            text: None,
        };
        let timestamp = clock.borrow_mut().receipt();
        let press = HostEvent::Input(InputEvent::MouseButton {
            button: kui_host::input::MouseButton::Left,
            pressed: true,
            modifiers: kui_host::input::Modifiers::default(),
            x: 10.0,
            y: 5.0,
            timestamp,
        });
        assert!(jobs.outbox.send(press), "refused, it waits");
        jobs.send_pointer_lost();
        let mut got = Vec::new();
        while jobs.outbox.flush() {
            got.push(rx.try_recv().expect("a filler or a sent event"));
        }
        while let Ok(event) = rx.try_recv() {
            got.push(event);
        }
        let got = got.split_off(room);
        let [
            HostEvent::Input(InputEvent::MouseButton {
                pressed: true,
                timestamp: first,
                ..
            }),
            HostEvent::Input(InputEvent::PointerCaptureLost { timestamp: sent }),
        ] = got.as_slice()
        else {
            panic!("the press, then the pointer loss: {got:?}");
        };
        assert_eq!(sent.instant, sent.received, "stamped at its receipt");
        assert!(sent.instant >= first.instant, "never before the one ahead");
    }

    /// A menu's command is kept as a key is: one the full channel refuses
    /// waits for room, one sent while events wait queues behind them even
    /// when the channel has room by then, so "type, paste, type" arrives in
    /// that order, and past the outbox's cap a command still waits where a
    /// pointer move is dropped.
    #[test]
    fn a_command_is_never_dropped_and_never_overtakes() {
        let (events, mut rx, room) = full_channel();
        let outbox = Outbox::new(events);
        assert!(outbox.send(text(1)), "a refused text input waits");
        rx.try_recv().expect("a filler");
        assert!(outbox.send(command(Command::Paste)), "queued, not sent");
        outbox.send(text(2));
        assert_eq!(
            received(&outbox, &mut rx, room - 1),
            ["text 1", "command Paste", "text 2"]
        );
        let (events, _rx, _) = full_channel();
        let outbox = Outbox::new(events);
        for _ in 0..OUTBOX_MAX {
            assert!(outbox.send(HostEvent::Occluded { occluded: true }));
        }
        assert!(!outbox.send(pointer_move(1.0)), "the control: dropped");
        assert!(outbox.send(command(Command::Copy)), "past the cap, kept");
        let last = outbox.waiting.borrow().back().map(kind);
        assert_eq!(last.as_deref(), Some("command Copy"));
    }

    /// The OS time of a key-down `ago` before now.
    #[cfg(feature = "testing")]
    fn key_at(ago: Duration) -> KeyTime {
        #[cfg(target_os = "macos")]
        let now = kui_frame::vsync::macos::host_time::host_now_ns() as f64 / 1e9;
        #[cfg(not(target_os = "macos"))]
        let now = 1.0;
        KeyTime::from_secs(now - ago.as_secs_f64())
    }

    /// How long before its receipt a stamp is.
    #[cfg(feature = "testing")]
    fn early(stamp: &kui_host::input::EventTimestamp) -> Duration {
        stamp.received.saturating_duration_since(stamp.instant)
    }

    /// The view's command goes down the channel as it is, in order, and
    /// takes no number: the next text input is still the first. With no
    /// key-down (a click) it is stamped at its receipt; with one, at the
    /// key's OS time the view hands over, and so are the commit's unmark
    /// before it and the press the menu took after it, with no current
    /// event read (this runs off the main thread, where there is none). The
    /// press takes no number either. A warm send allocates nothing, stamped
    /// either way, and nor does a warm press. A try whose keyed sends took
    /// long enough for the clock to refuse the key's time (a stopped or
    /// starved run) is made again.
    #[cfg(feature = "testing")]
    #[test]
    fn a_view_command_takes_no_number_and_allocates_nothing() {
        use kui_counters::alloc::Snapshot;
        /// How many times the keyed sends are made: a try whose sends took
        /// [`STALL`] or more (a run stopped or starved between the key's
        /// time and its stamps) says nothing about how old the stamps are,
        /// and is made again.
        const TRIES: u32 = 4;
        /// Well inside the oldest OS time the clock takes (kui-host's
        /// `MAX_OS_EVENT_AGE`, 250 ms), less the key's 5 ms.
        const STALL: Duration = Duration::from_millis(200);
        let mut tried = 0;
        let (host, mut rx, unmark, key) = loop {
            tried += 1;
            let (events, mut rx) = create_window_channel(WakeSlot::new() as Arc<dyn QueueWaker>);
            let (calls, _) = HostCallCell::counting(HostWindowId::next());
            let host = MainText {
                window: Weak::new(),
                calls,
                outbox: Rc::new(Outbox::new(events)),
                clock: Rc::new(RefCell::new(EventClock::new())),
                numbers: Rc::new(TextNumbers::default()),
                clipboard: None,
            };
            // With `metrics` (the workspace's runs unify it on), an OS time
            // before the FrameTimings epoch is raised to it, and the first
            // stamp made pins the epoch. Pin it first, then wait past the
            // key's 5 ms offset, so the key's time is after it in a fresh
            // process.
            let _ = kui_host::input::EventTimestamp::now();
            std::thread::sleep(Duration::from_millis(10));
            // The keyed sends first: a stamp is never before the one sent
            // before it, so a receipt sent first would raise the key's time.
            let before = Instant::now();
            let key = key_at(Duration::from_millis(5));
            let commit = TextFrom {
                key: None,
                at: Some(key),
                continues: true,
            };
            let unmark = host.send(TextInputEvent::Unmark, commit);
            host.command(
                Command::App(kui_types::CommandId(4)),
                String::new(),
                0,
                false,
                Some(key),
            );
            host.menu_took(key);
            let sent = before.elapsed();
            host.command(Command::Copy, String::new(), 0, false, None);
            let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            let [
                HostEvent::Input(InputEvent::Text {
                    timestamp: commit, ..
                }),
                HostEvent::Input(InputEvent::Command {
                    command: Command::App(kui_types::CommandId(4)),
                    timestamp: second,
                    ..
                }),
                HostEvent::Input(InputEvent::MenuTook { timestamp: took }),
                HostEvent::Input(InputEvent::Command {
                    command: Command::Copy,
                    timestamp: first,
                    ..
                }),
            ] = got.as_slice()
            else {
                panic!(
                    "the unmark, the command, the press and the click's command, in order: {:?}",
                    got.iter().map(kind).collect::<Vec<_>>()
                );
            };
            assert!(commit.received >= before && second.received >= commit.received);
            assert!(took.received >= second.received && first.received >= took.received);
            assert_eq!(first.instant, first.received, "no key-down: its receipt");
            if cfg!(target_os = "macos") {
                if sent >= STALL {
                    assert!(
                        tried < TRIES,
                        "in all {TRIES} tries the keyed sends took {STALL:?} or more"
                    );
                    eprintln!(
                        "the keyed sends took {sent:?}: the stamps' age says nothing \
                         (try {tried} of {TRIES})"
                    );
                    continue;
                }
                // At most the oldest OS time the clock takes, so only a
                // stall past it fails, and a try with one is made again.
                for (stamp, what) in [
                    (commit, "the unmark"),
                    (second, "the command"),
                    (took, "the press"),
                ] {
                    let early = early(stamp);
                    assert!(
                        early >= Duration::from_millis(4) && early <= Duration::from_millis(250),
                        "{what}: the key's OS time, {early:?} before its receipt"
                    );
                }
                assert_eq!(
                    (second.instant, took.instant),
                    (commit.instant, commit.instant),
                    "the command and the press keep the key's time after the unmark"
                );
            }
            break (host, rx, unmark, key);
        };
        assert_eq!(
            host.numbers.next(false),
            TextEntry {
                seq: unmark.seq + 1,
                comp_start: unmark.seq + 1
            },
            "the commands and the press took no number"
        );
        let planted = Snapshot::now();
        drop(std::hint::black_box(Box::new(0_u64)));
        assert_eq!(
            Snapshot::now().since(planted).allocs(),
            1,
            "the counter counts"
        );
        let before = Snapshot::now();
        for _ in 0..64 {
            host.command(Command::Undo, String::new(), 0, true, Some(key));
            host.menu_took(key);
            host.command(Command::SelectAll, String::new(), 0, false, None);
            while rx.try_recv().is_ok() {}
        }
        let made = Snapshot::now().since(before).allocs();
        assert_eq!(made, 0, "a warm command send allocated {made} times");
    }

    /// A Paste reads the pasteboard on the main thread: none with no
    /// pasteboard or an empty one, else its text, which goes down the
    /// channel with the command, line breaks and all, with the mark the
    /// owed calls returned (the number of the last clipboard write taken,
    /// also with the window gone) and its repeat flag. Sending a Paste
    /// whose text is read allocates nothing more: the text moves into the
    /// event.
    #[cfg(feature = "testing")]
    #[test]
    fn a_paste_reads_the_pasteboard_and_carries_its_text() {
        use kui_counters::alloc::Snapshot;
        use kui_host::app::clipboard::MemoryClipboardService;
        use kui_host::app::host_calls::HostCalls;
        let (events, mut rx) = create_window_channel(WakeSlot::new() as Arc<dyn QueueWaker>);
        let (calls, _) = HostCallCell::counting(HostWindowId::next());
        let mut host = MainText {
            window: Weak::new(),
            calls: Arc::clone(&calls),
            outbox: Rc::new(Outbox::new(events)),
            clock: Rc::new(RefCell::new(EventClock::new())),
            numbers: Rc::new(TextNumbers::default()),
            clipboard: None,
        };
        assert_eq!(host.read_clipboard(), None, "no pasteboard");
        let clipboard = Arc::new(MemoryClipboardService::new());
        host.clipboard = Some(Arc::clone(&clipboard) as Arc<dyn ClipboardService>);
        assert_eq!(host.read_clipboard(), None, "an empty pasteboard");
        clipboard
            .write_text("a\nb")
            .expect("the memory board takes it");
        assert_eq!(host.make_calls(), 0, "no write taken yet");
        calls.write(HostCalls {
            clipboard: Some((3, Arc::from("copied"))),
            ..HostCalls::default()
        });
        let _ = calls.take();
        let seen = host.make_calls();
        assert_eq!(seen, 3, "the window gone: the last number taken");
        let text = host.read_clipboard().expect("its text");
        host.command(Command::Paste, text, seen, true, None);
        match rx.try_recv() {
            Ok(HostEvent::Input(InputEvent::Command {
                command: Command::Paste,
                text,
                seen,
                repeat,
                ..
            })) => assert_eq!((text.as_str(), seen, repeat), ("a\nb", 3, true)),
            other => panic!("the paste: {:?}", other.as_ref().map(kind)),
        }
        let texts: Vec<String> = (0..64).map(|at| format!("pasted {at}")).collect();
        let planted = Snapshot::now();
        drop(std::hint::black_box(Box::new(0_u64)));
        assert_eq!(
            Snapshot::now().since(planted).allocs(),
            1,
            "the counter counts"
        );
        let before = Snapshot::now();
        for text in texts {
            host.command(Command::Paste, text, 3, false, None);
            while rx.try_recv().is_ok() {}
        }
        let made = Snapshot::now().since(before).allocs();
        assert_eq!(
            made, 0,
            "a paste's send allocated {made} times past its text"
        );
    }

    /// A key-up the full channel refuses waits for room and arrives, so no
    /// key is left held.
    #[test]
    fn a_key_up_the_full_channel_refuses_arrives() {
        let (events, mut rx, room) = full_channel();
        let outbox = Outbox::new(events);
        outbox.send(release(Key::Character('a')));
        assert!(outbox.waits(), "kept");
        assert_eq!(received(&outbox, &mut rx, room), ["release Character('a')"]);
    }

    /// A Tab the full channel refuses waits for room, and the typing after
    /// it queues behind it even when the channel has room by then, so it
    /// goes to the field the Tab moved to.
    #[test]
    fn a_tab_the_full_channel_refuses_arrives_before_the_typing_after_it() {
        let (events, mut rx, room) = full_channel();
        let outbox = Outbox::new(events);
        outbox.send(press(Key::Named(NamedKey::Tab)));
        assert!(outbox.waits(), "kept");
        rx.try_recv().expect("a filler");
        outbox.send(text(1));
        assert_eq!(
            received(&outbox, &mut rx, room - 1),
            ["press Named(Tab)", "text 1"]
        );
    }

    /// With nothing waiting, a pointer move the full channel refuses is
    /// dropped; any other event waits, and every event sent after it,
    /// pointer moves included, queues behind it in order. In the full
    /// channel, the occlusion sent after the move takes its place: the only
    /// loss.
    #[test]
    fn only_a_pointer_move_is_dropped_and_nothing_overtakes_a_waiting_event() {
        let (events, mut rx, room) = full_channel();
        let outbox = Outbox::new(events);
        assert!(
            !outbox.send(pointer_move(1.0)),
            "a dropped move does not reach the loop"
        );
        assert!(!outbox.waits(), "dropped");
        assert!(outbox.send(text(1)), "a refused text input waits");
        outbox.send(pointer_move(2.0));
        outbox.send(HostEvent::Occluded { occluded: true });
        outbox.send(text(2));
        let waiting: Vec<_> = outbox.waiting.borrow().iter().map(kind).collect();
        assert_eq!(waiting, ["text 1", "move 2", "occluded true", "text 2"]);
        assert_eq!(
            received(&outbox, &mut rx, room),
            ["text 1", "occluded true", "text 2"],
            "the occlusion took the move's place in the channel"
        );
    }

    /// Past its cap the outbox drops pointer moves and keeps every other
    /// event, and a closed channel empties it and gives back the room it
    /// grew.
    #[test]
    fn a_full_outbox_drops_only_pointer_moves_and_a_closed_channel_empties_it() {
        let (events, rx, _) = full_channel();
        let outbox = Outbox::new(events);
        assert!(outbox.send(text(1)), "a refused text input waits");
        for _ in 1..OUTBOX_MAX {
            assert!(outbox.send(HostEvent::Occluded { occluded: true }));
        }
        assert_eq!(outbox.waiting.borrow().len(), OUTBOX_MAX);
        assert!(
            !outbox.send(pointer_move(1.0)),
            "past the cap, a pointer move is dropped"
        );
        assert!(
            outbox.send(release(Key::Character('a'))),
            "past the cap, a key-up waits"
        );
        assert!(outbox.send(text(2)), "past the cap, a text input waits");
        let waiting = outbox.waiting.borrow();
        let tail: Vec<_> = waiting.range(OUTBOX_MAX..).map(kind).collect();
        assert_eq!(
            tail,
            ["release Character('a')", "text 2"],
            "the move dropped"
        );
        let grown = waiting.capacity();
        assert!(grown > OUTBOX_MAX, "grown past the cap");
        assert!(outbox.over.get(), "past the cap, warned");
        drop(waiting);
        drop(rx);
        assert!(!outbox.flush(), "a closed channel");
        assert!(!outbox.waits(), "emptied");
        assert!(
            outbox.waiting.borrow().capacity() < grown,
            "the room given back"
        );
        assert!(!outbox.over.get(), "the warning rearmed");
    }

    fn app_event(n: u32) -> HostEvent {
        HostEvent::App(kui_host::app::app_events::AppEvent::OpenUrl(format!(
            "kuiproof://lost/{n}"
        )))
    }

    /// The `lost` field of each warning `run` logs on this thread (0 for a
    /// warning with none). No warning is missed for another thread having
    /// reached its line first ([`kui_host::testing::hold_interest`]).
    fn lost_warnings(run: impl FnOnce()) -> Vec<u64> {
        use std::sync::Mutex;

        struct Lost(Arc<Mutex<Vec<u64>>>);

        struct Field(u64);

        impl tracing::field::Visit for Field {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                if field.name() == "lost" {
                    self.0 = value;
                }
            }

            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }

        impl tracing::Subscriber for Lost {
            fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
                *metadata.level() <= tracing::Level::WARN
            }

            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }

            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

            fn event(&self, event: &tracing::Event<'_>) {
                let mut lost = Field(0);
                event.record(&mut lost);
                self.0.lock().expect("no panic held it").push(lost.0);
            }

            fn enter(&self, _: &tracing::span::Id) {}

            fn exit(&self, _: &tracing::span::Id) {}
        }

        kui_host::testing::hold_interest();
        let warnings = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lost(Arc::clone(&warnings)), run);
        std::mem::take(&mut *warnings.lock().expect("no panic held it"))
    }

    /// F-753 (1): once the window's loop has ended its channel is closed,
    /// and every app event it can no longer take is counted, with input
    /// lost beside it not: one sent then (the sink's send returns false),
    /// those waiting when a flush finds the channel closed, and those still
    /// waiting at the exit, counted once whether or not another share of
    /// the outbox (the text view's) outlives it, or at the outbox's drop if
    /// that comes first. The outbox's first loss warns, with its count;
    /// later ones log at debug.
    #[test]
    fn app_events_the_closed_channel_refuses_are_counted() {
        let (events, rx) = create_window_channel(WakeSlot::new() as Arc<dyn QueueWaker>);
        let outbox = Outbox::new(events);
        drop(rx);
        let warned = lost_warnings(|| {
            assert!(!outbox.send(app_event(1)), "refused: the loop has ended");
            assert!(!outbox.send(text(1)));
            assert!(!outbox.send(app_event(2)));
        });
        assert_eq!(outbox.lost_apps.get(), 2, "the app events, not the text");
        assert_eq!(warned, [1], "the first loss warns, with its count");

        let (events, rx, _) = full_channel();
        let outbox = Outbox::new(events);
        for event in [app_event(3), text(2), app_event(4)] {
            assert!(outbox.send(event), "waits for room");
        }
        drop(rx);
        let warned = lost_warnings(|| assert!(!outbox.flush(), "closed"));
        assert_eq!(outbox.lost_apps.get(), 2, "both waiting");
        assert_eq!(warned, [2]);

        let (events, _rx, _) = full_channel();
        let outbox = Rc::new(Outbox::new(events));
        let view = Rc::clone(&outbox);
        for event in [app_event(5), app_event(6), text(3), app_event(7)] {
            assert!(outbox.send(event), "waits for room");
        }
        let warned = lost_warnings(|| outbox.end());
        assert_eq!(warned, [3], "still waiting at the exit");
        let warned = lost_warnings(|| drop((outbox, view)));
        assert!(warned.is_empty(), "counted once: {warned:?}");

        let (events, _rx, _) = full_channel();
        let outbox = Outbox::new(events);
        assert!(outbox.send(app_event(8)), "waits for room");
        let warned = lost_warnings(|| drop(outbox));
        assert_eq!(warned, [1], "still waiting at an outbox's drop");
    }

    /// D4: a UI thread that ended in time has dropped its reference, so
    /// the window drops on the main thread, in `end`.
    #[test]
    fn an_ended_ui_thread_leaves_the_window_to_drop_on_the_caller() {
        let (dropped_tx, dropped) = mpsc::channel();
        let window = Arc::new(DropProbe(dropped_tx));
        let (release, released) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let handle = holding(&window, released, done_tx);
        drop(release);
        crate::test_time::recv(&done, crate::test_time::NO_HURRY)
            .expect("the thread dropped its reference");
        let hidden = Cell::new(false);
        let exit = end(handle, window, crate::test_time::NO_HURRY, |_| {
            hidden.set(true);
        });
        assert_eq!(exit, UiThreadExit::Returned);
        assert!(!hidden.get(), "an ended thread's window is not hidden");
        assert_eq!(
            dropped.try_recv(),
            Ok(thread::current().id()),
            "dropped by end, on the caller's thread"
        );
    }

    /// D4: a UI thread still running at the timeout is detached, its window
    /// hidden, and the caller's reference kept, so the thread's is never
    /// the last: when it drops its own, the window stays.
    #[test]
    fn a_detached_ui_thread_never_drops_the_last_window() {
        let (dropped_tx, dropped) = mpsc::channel();
        let window = Arc::new(DropProbe(dropped_tx));
        let (release, released) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let handle = holding(&window, released, done_tx);
        let hidden = Cell::new(false);
        let exit = end(handle, window, Duration::ZERO, |_| hidden.set(true));
        assert_eq!(exit, UiThreadExit::Detached);
        assert!(hidden.get(), "a detached thread's window is hidden");
        drop(release);
        crate::test_time::recv(&done, crate::test_time::NO_HURRY)
            .expect("the thread dropped its reference");
        assert_eq!(
            dropped.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "the window was not dropped on the UI thread"
        );
    }

    /// The options with size `size` and limits `min` and `max`.
    fn limited(size: Size, min: Option<Size>, max: Option<Size>) -> WindowOptions {
        WindowOptions {
            size,
            min_size: min,
            max_size: max,
            ..WindowOptions::default()
        }
    }

    /// The content size winit is given for `options`, in points.
    fn opening_size(options: &WindowOptions) -> Option<winit::dpi::Size> {
        window_attributes(options)
            .expect("limits that hold")
            .inner_size
    }

    /// A logical size of `width` by `height` points, as winit holds one.
    fn logical(width: f64, height: f64) -> winit::dpi::Size {
        winit::dpi::Size::Logical(LogicalSize::new(width, height))
    }

    /// A1: the window opens at its size clamped into its limits, axis by
    /// axis; a size inside them, or with none, opens as it is.
    #[test]
    fn the_size_opens_clamped_into_its_limits() {
        let (min, max) = (Size::new(400.0, 300.0), Size::new(1200.0, 900.0));
        let at = |size| opening_size(&limited(size, Some(min), Some(max)));
        assert_eq!(
            at(Size::new(100.0, 50.0)),
            Some(logical(400.0, 300.0)),
            "raised"
        );
        assert_eq!(
            at(Size::new(2000.0, 1000.0)),
            Some(logical(1200.0, 900.0)),
            "lowered"
        );
        assert_eq!(
            at(Size::new(100.0, 1000.0)),
            Some(logical(400.0, 900.0)),
            "each axis on its own"
        );
        // The control: a size inside the limits, and one with none, open
        // as they are.
        assert_eq!(at(Size::new(640.0, 480.0)), Some(logical(640.0, 480.0)));
        let free = limited(Size::new(100.0, 50.0), None, None);
        assert_eq!(opening_size(&free), Some(logical(100.0, 50.0)));
        let floor = limited(Size::new(100.0, 50.0), Some(min), None);
        assert_eq!(
            opening_size(&floor),
            Some(logical(400.0, 300.0)),
            "a minimum alone"
        );
        let ceiling = limited(Size::new(2000.0, 50.0), None, Some(max));
        assert_eq!(
            opening_size(&ceiling),
            Some(logical(1200.0, 50.0)),
            "a maximum alone"
        );
    }

    /// A1: the limits reach winit in points with the rest of the window's
    /// attributes, so the scale a display gives them is no scale at all:
    /// AppKit keeps them in points through a scale change. A side without
    /// a bound is `f32::MAX`, winit's own value for no maximum.
    #[test]
    fn the_limits_reach_winit_in_points_with_the_window_s_attributes() {
        let options = WindowOptions {
            title: "limits".to_owned(),
            resizable: true,
            ..limited(
                Size::new(800.0, 600.0),
                Some(Size::new(480.0, 320.0)),
                Some(Size::new(f32::INFINITY, 1000.0)),
            )
        };
        let attributes = window_attributes(&options).expect("limits that hold");
        assert_eq!(attributes.min_inner_size, Some(logical(480.0, 320.0)));
        assert_eq!(
            attributes.max_inner_size,
            Some(logical(f64::from(f32::MAX), 1000.0)),
            "an infinite side is unbounded"
        );
        assert_eq!(attributes.title, "limits");
        assert!(attributes.resizable);
        assert!(!attributes.visible, "hidden until the loop starts");
        for limit in [attributes.min_inner_size, attributes.max_inner_size] {
            let limit = limit.expect("a limit");
            assert_eq!(
                limit.to_logical::<f64>(1.0),
                limit.to_logical::<f64>(2.0),
                "the same points at any scale"
            );
        }
        // The control: a size in device pixels would move with the scale.
        let pixels = winit::dpi::Size::Physical(PhysicalSize::new(960, 640));
        assert_ne!(pixels.to_logical::<f64>(1.0), pixels.to_logical::<f64>(2.0));
        let none = window_attributes(&WindowOptions::default()).expect("no limits");
        assert_eq!(
            (none.min_inner_size, none.max_inner_size),
            (None, None),
            "no limits by default"
        );
    }

    /// The options hold a bar checked when it was made: the default, the
    /// app menu, Edit and Window, as the program builds; a bar that breaks
    /// a rule is never a `CheckedBar`, so `run` has none to check.
    #[test]
    fn the_options_hold_a_checked_bar() {
        let bar = WindowOptions::default().config.menu_bar;
        assert_eq!(*bar, kui_types::CheckedBar::STANDARD);
        assert_eq!(bar.menus(), [Menu::app(&[]), Menu::Edit, Menu::Window]);
        assert!(kui_types::CheckedBar::new(&[Menu::Edit]).is_err());
    }

    /// A1: limits that cannot hold fail the run with both limits, before
    /// any device or window; equal limits, a zero minimum and an infinite
    /// maximum hold.
    #[test]
    fn limits_that_cannot_hold_fail_the_run() {
        let size = Size::new(800.0, 600.0);
        let refused = [
            (Some(Size::new(500.0, 100.0)), Some(Size::new(400.0, 900.0))),
            (Some(Size::new(100.0, 500.0)), Some(Size::new(900.0, 400.0))),
            (Some(Size::new(f32::NAN, 100.0)), None),
            (None, Some(Size::new(400.0, f32::NAN))),
            (Some(Size::new(-1.0, 100.0)), None),
            (None, Some(Size::new(400.0, -1.0))),
            (Some(Size::new(f32::INFINITY, 100.0)), None),
        ];
        for (min, max) in refused {
            let error = window_attributes(&limited(size, min, max)).err();
            assert!(
                matches!(
                    error,
                    Some(RunError::SizeLimits { min: m, max: x })
                        if format!("{:?}", (m, x)) == format!("{:?}", (min, max))
                ),
                "{min:?} {max:?}: {error:?}"
            );
        }
        // `run` checks them first: it makes no device, no event loop (which
        // a test thread could not make) and no window.
        struct Nothing;
        impl Body for Nothing {}
        let (min, max) = refused[0];
        let ran = run(limited(size, min, max), |_| Nothing);
        assert!(matches!(ran, Err(RunError::SizeLimits { .. })), "{ran:?}");
        // The control: limits that hold.
        let held = [
            (Some(size), Some(size)),
            (Some(Size::ZERO), None),
            (None, Some(Size::INFINITY)),
            (
                Some(Size::new(0.0, 600.0)),
                Some(Size::new(f32::INFINITY, 600.0)),
            ),
        ];
        for (min, max) in held {
            let attributes = window_attributes(&limited(size, min, max));
            assert!(attributes.is_ok(), "{min:?} {max:?}");
        }
    }

    /// The close button, the menu's Quit and the OS's quit request all
    /// start one close: the window marked closing before it hides (it takes
    /// no new sheet), hidden, the UI thread asked to end (and it ends), and
    /// the instant the main thread gives up set. Asked again while the run
    /// ends (a second ⌘Q, a quit after the close button), nothing changes.
    /// The join then finds the thread ended and the window drops on the main
    /// thread, as after any close. The join comes after the thread's exit
    /// notice, so it returns at once: the exit bound is passed to it but
    /// does not bind here (another test's slow handler shows it binding).
    #[test]
    fn a_close_or_a_quit_starts_one_close_that_ends_the_ui_thread() {
        use kui_host::app::wake::WakeReason;

        let wake = WakeSlot::new();
        let looping = Arc::clone(&wake);
        let (ended_tx, ended) = mpsc::channel();
        let handle = UiThread {
            name: "kui-ui-quit-test".to_owned(),
            on_exit: Some(Box::new(move || {
                let _ = ended_tx.send(());
            })),
            on_death: None,
        }
        .spawn_with(Arc::clone(&wake), move || {
            // The window loop's top: it ends at `SHUTDOWN`.
            while !looping.take_channels().contains(WakeReason::SHUTDOWN) {
                looping.wait();
            }
        })
        .expect("spawn");
        // The control: the thread runs until asked.
        assert!(ended.recv_timeout(Duration::from_millis(50)).is_err());
        let (dropped_tx, dropped) = mpsc::channel();
        let window = Arc::new(DropProbe(dropped_tx));
        let hides = Cell::new(0);
        let begun = Cell::new(false);
        let steps = RefCell::new(Vec::new());
        let capture = |_: &DropProbe| steps.borrow_mut().push("capture");
        let hide = |_: &DropProbe| {
            assert!(begun.get(), "marked closing before the hide");
            hides.set(hides.get() + 1);
            steps.borrow_mut().push("hide");
        };
        let (mut closing, now) = (None, Instant::now());
        let started = begin_close(
            &mut closing,
            &begun,
            &handle,
            &*window,
            capture,
            hide,
            || now,
        );
        assert!(started);
        assert_eq!(closing, Some(now + UI_THREAD_EXIT_TIMEOUT));
        assert_eq!(hides.get(), 1, "hidden at once");
        assert!(begun.get(), "marked closing");
        // The session's last capture is taken while the window still shows.
        assert_eq!(*steps.borrow(), ["capture", "hide"], "the capture's place");
        let again = || unreachable!("a close asked again reads no clock");
        let no_capture = |_: &DropProbe| unreachable!("a close asked again captures nothing");
        assert!(!begin_close(
            &mut closing,
            &begun,
            &handle,
            &*window,
            no_capture,
            hide,
            again
        ));
        assert_eq!(closing, Some(now + UI_THREAD_EXIT_TIMEOUT), "kept");
        assert_eq!(hides.get(), 1, "hidden once");
        assert!(begun.get(), "still marked closing");
        crate::test_time::recv(&ended, crate::test_time::NO_HURRY)
            .expect("the UI thread ended at the shutdown");
        // Its completion signal went before the exit notice, so the join
        // finds the thread ended and returns at once, however long a stop
        // came between the two: the exit bound passed to it never binds.
        let exit = end(handle, window, UI_THREAD_EXIT_TIMEOUT, |_| {
            unreachable!("an ended thread's window is not hidden again")
        });
        assert_eq!(exit, UiThreadExit::Returned);
        assert_eq!(dropped.try_recv(), Ok(thread::current().id()));
    }

    /// A resize reaches the loop in points, at the window's scale, and
    /// keeps that scale.
    #[test]
    fn a_resize_reaches_the_loop_in_points() {
        let mut scale = 2.0;
        let event = host_event(
            &WindowEvent::Resized(PhysicalSize::new(1600, 1200)),
            &mut scale,
            || unreachable!("a resize reads no size"),
        );
        let Some(HostEvent::Resized { geometry }) = event else {
            panic!("{event:?}")
        };
        assert_eq!(geometry.logical_size, Size::new(800.0, 600.0));
        assert_eq!(geometry.scale_factor, 2.0);
        assert_eq!(geometry.physical_size(), (1600, 1200));
        assert_eq!(scale, 2.0);
    }

    /// A scale change to another scale than the window's now is stale
    /// (winit's launch change, after the session's set put the window on a
    /// display of another scale); one to the scale now is not.
    #[test]
    fn a_scale_change_to_another_scale_than_now_is_stale() {
        assert!(stale_scale(2.0, 1.0), "winit's launch change on the panel");
        assert!(stale_scale(1.0, 2.0));
        assert!(!stale_scale(2.0, 2.0), "a change to the scale now");
        assert!(!stale_scale(1.0, 1.0));
    }

    /// The translator sees no dropped scale change, whose scale it would take
    /// while the loop keeps the window's: pointer positions would then be in
    /// other points than the layout's until the next change. winit's scale
    /// change cannot be made here, so a move stands for it: what the
    /// translator keeps of it, the cursor, shows in the next press.
    #[test]
    fn a_dropped_scale_change_does_not_reach_the_translator() {
        use winit::dpi::PhysicalPosition;
        use winit::event::{DeviceId, ElementState, MouseButton};
        let device_id = DeviceId::dummy();
        let changes_state = WindowEvent::CursorMoved {
            device_id,
            position: PhysicalPosition::new(40.0, 8.0),
        };
        let press = WindowEvent::MouseInput {
            device_id,
            state: ElementState::Pressed,
            button: MouseButton::Left,
        };
        for (step, inputs, x) in [
            (ScaleStep::Drop, 0, 0.0),
            (ScaleStep::Forward, 1, 40.0),
            (ScaleStep::WindowSize, 1, 40.0),
        ] {
            let mut translator = InputTranslator::new(1.0);
            let mut clock = EventClock::new();
            let given = translated(step, &mut translator, &changes_state, &mut clock);
            assert_eq!(given.count(), inputs, "{step:?}");
            let pressed: Vec<_> =
                translated(ScaleStep::Forward, &mut translator, &press, &mut clock).collect();
            let [HostEvent::Input(InputEvent::MouseButton { x: pressed_x, .. })] =
                pressed.as_slice()
            else {
                panic!("one press: {pressed:?}");
            };
            assert_eq!(*pressed_x, x, "{step:?}: where the press lands");
        }
    }

    /// winit sends a scale change, then a resize sized at that change's
    /// scale. After a stale change (dropped), that resize goes to the loop
    /// at the window's own size; any event clears it, and a change to the
    /// scale now leaves its resize as winit gives it.
    #[test]
    fn the_resize_after_a_stale_scale_change_takes_the_window_s_size() {
        let mut dropped = false;
        let mut step = |change, resize| scale_step(change, resize, || 1.0, &mut dropped);
        assert_eq!(step(Some(2.0), false), ScaleStep::Drop, "the launch change");
        assert_eq!(step(None, true), ScaleStep::WindowSize, "its resize, at 2x");
        assert_eq!(step(None, true), ScaleStep::Forward, "a later resize");
        assert_eq!(step(Some(2.0), false), ScaleStep::Drop);
        assert_eq!(step(None, false), ScaleStep::Forward, "another event");
        assert_eq!(step(None, true), ScaleStep::Forward, "a resize after it");
        assert_eq!(
            step(Some(1.0), false),
            ScaleStep::Forward,
            "to the scale now"
        );
        assert_eq!(step(None, true), ScaleStep::Forward, "and its resize");
        let geometry = points_geometry(LogicalSize::new(900.0, 600.0), 1.0);
        assert_eq!(geometry.logical_size, Size::new(900.0, 600.0));
        assert_eq!(geometry.physical_size(), (900, 600));
    }

    /// Occlusion reaches the loop as it is. A redraw request, a close,
    /// focus and the window's end are not host events here: the loop's own
    /// frames present at a show and a resize, the close is the runner's,
    /// and focus is input, the translator's.
    #[test]
    fn occlusion_reaches_the_loop_and_nothing_else_does() {
        let mut scale = 1.0;
        let mut one = |event| host_event(&event, &mut scale, || unreachable!("no size read"));
        assert!(matches!(
            one(WindowEvent::Occluded(true)),
            Some(HostEvent::Occluded { occluded: true })
        ));
        assert!(matches!(
            one(WindowEvent::Occluded(false)),
            Some(HostEvent::Occluded { occluded: false })
        ));
        for other in [
            WindowEvent::RedrawRequested,
            WindowEvent::CloseRequested,
            WindowEvent::Focused(true),
            WindowEvent::Destroyed,
        ] {
            assert!(one(other).is_none());
        }
    }

    /// `F-219`: winit's theme change reaches the loop as the OS colour
    /// scheme.
    #[test]
    fn a_theme_change_reaches_the_loop_as_its_colour_scheme() {
        let mut scale = 2.0;
        let mut one = |event| host_event(&event, &mut scale, || unreachable!("no size read"));
        assert!(matches!(
            one(WindowEvent::ThemeChanged(winit::window::Theme::Light)),
            Some(HostEvent::ThemeChanged {
                scheme: SystemColorScheme::Light
            })
        ));
        assert!(matches!(
            one(WindowEvent::ThemeChanged(winit::window::Theme::Dark)),
            Some(HostEvent::ThemeChanged {
                scheme: SystemColorScheme::Dark
            })
        ));
    }

    /// `F-219`: a preference change the full channel refused leaves the
    /// flags kept as they were, so the next notification sends it again;
    /// an unchanged reading sends nothing.
    #[test]
    fn a_refused_preference_change_is_sent_again_on_the_next_notification() {
        let (mut reduce, mut low) = (false, false);
        assert!(!sync_system_preferences(
            &mut reduce,
            &mut low,
            true,
            false,
            |_| false
        ));
        assert!(!reduce && !low, "a refusal keeps the last flags taken");
        let mut sent = Vec::new();
        assert!(sync_system_preferences(
            &mut reduce,
            &mut low,
            true,
            false,
            |event| {
                sent.push(event);
                true
            }
        ));
        assert!(reduce && !low);
        assert!(matches!(
            sent[..],
            [HostEvent::SystemPreferencesChanged {
                reduce_motion: true,
                low_power: false
            }]
        ));
        assert!(!sync_system_preferences(
            &mut reduce,
            &mut low,
            true,
            false,
            |event| {
                sent.push(event);
                true
            }
        ));
        assert_eq!(sent.len(), 1, "an unchanged reading sends nothing");
    }

    /// The app's active state goes to the loop only when it changed since
    /// the last one taken (active, the core's own, at first), and a refused
    /// one is sent again at the next notification.
    #[test]
    fn the_app_s_active_state_is_sent_on_a_change_and_again_after_a_refusal() {
        let mut last = true;
        let mut sent = Vec::new();
        let mut sync = |last: &mut bool, now, taken| {
            sync_app_active(last, now, |event| {
                sent.push(event);
                taken
            })
        };
        assert!(
            !sync(&mut last, true, true),
            "the core's own state is not sent"
        );
        assert!(!sync(&mut last, false, false));
        assert!(last, "a refusal keeps the last taken");
        assert!(sync(&mut last, false, true));
        assert!(!last);
        assert!(
            !sync(&mut last, false, true),
            "an unchanged state sends nothing"
        );
        assert!(sync(&mut last, true, true));
        assert!(last);
        let changes: Vec<bool> = sent
            .iter()
            .map(|event| match event {
                HostEvent::AppActiveChanged { active } => *active,
                other => panic!("not the app's state: {other:?}"),
            })
            .collect();
        assert_eq!(
            changes,
            [false, false, true],
            "the refused one, then each change"
        );
    }

    /// A window event's inputs go after the app's state when the watch saw
    /// it change (the blur after the resign), and alone when it did not;
    /// the watch's later notice then changes nothing.
    #[test]
    fn the_app_s_state_goes_before_an_event_s_inputs_and_its_notice_then_sends_nothing() {
        let (seen, mut last, mut sent) = (AtomicBool::new(true), true, Vec::new());
        let mut take = |last: &mut bool| {
            hand_on(&seen, last, [HostEvent::RedrawRequested], |event| {
                sent.push(match event {
                    HostEvent::AppActiveChanged { active } => format!("app {active}"),
                    HostEvent::RedrawRequested => "input".to_owned(),
                    other => panic!("not sent here: {other:?}"),
                });
                true
            });
        };
        take(&mut last);
        seen.store(false, Ordering::Relaxed);
        take(&mut last);
        assert!(!last, "the resign taken");
        take(&mut last);
        let notice = sync_app_active(&mut last, seen.load(Ordering::Relaxed), |_| {
            panic!("the notice sent the resign again")
        });
        assert!(!notice);
        seen.store(true, Ordering::Relaxed);
        take(&mut last);
        assert_eq!(
            sent,
            ["input", "app false", "input", "input", "app true", "input"],
            "the state before the inputs of the event that found it changed"
        );
    }

    /// An input setting (F-928) goes to the loop only when it changed since
    /// the last one taken, and a refused one is sent again at the next read.
    #[test]
    fn an_input_setting_is_sent_on_a_change_and_again_after_a_refusal() {
        let (off, jumps) = (
            InputPreferences::default(),
            InputPreferences {
                scroll_track_jumps: true,
                ..InputPreferences::default()
            },
        );
        let mut last = off;
        let mut sent = Vec::new();
        let mut sync = |last: &mut InputPreferences, now, taken| {
            sync_input_preferences(last, now, |event| {
                sent.push(event);
                taken
            })
        };
        assert!(
            !sync(&mut last, off, true),
            "the core's own settings are not sent"
        );
        assert!(!sync(&mut last, jumps, false));
        assert_eq!(last, off, "a refusal keeps the last taken");
        assert!(sync(&mut last, jumps, true));
        assert_eq!(last, jumps);
        assert!(
            !sync(&mut last, jumps, true),
            "an unchanged read sends nothing"
        );
        assert!(sync(&mut last, off, true));
        assert_eq!(last, off);
        let changes: Vec<bool> = sent
            .iter()
            .map(|event| match event {
                HostEvent::InputPreferencesChanged(p) => p.scroll_track_jumps,
                other => panic!("not an input setting: {other:?}"),
            })
            .collect();
        assert_eq!(
            changes,
            [true, true, false],
            "the refused one, then each change"
        );
    }

    /// What a run reads as it starts is the OS's own: today, and the
    /// locale with the user's overrides. It needs no window.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_run_starts_with_the_users_locale_and_today() {
        let live = LiveLocale::start().expect("the reader thread");
        let read = kui_frame::counted::until(Duration::from_mins(1), || live.route.start_now().1);
        assert!(read, "the run did not start the read");
        let facts = live.opening().expect("the start read");
        assert_ne!(facts.today, kui_locale::CivilDate::EPOCH);
        let os = kui_host::app::locale_source::read_locale(None).locale;
        assert!(facts.locale.same_facts(&os), "{:?}", facts.locale.id());
    }

    fn locale_facts(seq: u64) -> LocaleFacts {
        LocaleFacts::new(
            kui_locale::Locale::ascii(),
            kui_locale::CivilDate::EPOCH,
            0,
            seq,
        )
    }

    /// The locale route's newest facts go to the loop only when past the
    /// last it took, and a refused send is sent again at the next notice.
    #[test]
    fn locale_facts_are_sent_once_each_and_again_after_a_refusal() {
        let mut last = 0;
        let mut sent = Vec::new();
        let mut sync = |last: &mut u64, seq, taken| {
            sync_locale(last, locale_facts(seq), |event| {
                sent.push(event);
                taken
            })
        };
        assert!(!sync(&mut last, 1, false));
        assert_eq!(last, 0, "a refusal keeps the last taken");
        assert!(sync(&mut last, 1, true));
        assert_eq!(last, 1);
        assert!(!sync(&mut last, 1, true), "facts taken are not sent again");
        assert!(sync(&mut last, 3, true));
        assert!(!sync(&mut last, 2, true), "older facts are not sent");
        let seqs: Vec<u64> = sent
            .iter()
            .map(|event| match event {
                HostEvent::LocaleChanged(facts) => facts.seq,
                other => panic!("not locale facts: {other:?}"),
            })
            .collect();
        assert_eq!(seqs, [1, 1, 3], "the refused one, then each newer one");
    }

    /// A full channel keeps the locale facts, in order behind what waits.
    #[test]
    fn a_full_outbox_keeps_locale_facts_in_order() {
        let (events, _rx, _) = full_channel();
        let outbox = Outbox::new(events);
        assert!(outbox.send(text(1)));
        assert!(outbox.send(HostEvent::LocaleChanged(locale_facts(1))));
        assert!(outbox.send(text(2)));
        let waiting = outbox.waiting.borrow();
        assert_eq!(waiting.len(), 3);
        assert!(
            matches!(&waiting[1], HostEvent::LocaleChanged(facts) if facts.seq == 1),
            "{:?}",
            waiting[1]
        );
    }

    /// No event but a Tab reads the OS input settings (F-978): a key gain,
    /// a press, a release, a move, a redraw, a close and a loss of key read
    /// nothing, as the track-click choice comes by its observer. A Tab's
    /// key-down is `tab_down`'s (winit's key events cannot be made outside
    /// winit).
    #[test]
    fn no_event_but_a_tab_reads_the_settings() {
        use winit::dpi::PhysicalPosition;
        use winit::event::{DeviceId, ElementState, MouseButton};
        let mouse = |state| WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state,
            button: MouseButton::Left,
        };
        for event in [
            WindowEvent::Focused(true),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
            WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(4.0, 4.0),
            },
            WindowEvent::RedrawRequested,
            WindowEvent::CloseRequested,
            WindowEvent::Focused(false),
        ] {
            assert!(!reads_keyboard_access(&event), "{event:?}");
        }
    }

    /// A Tab's first key-down counts as a Tab (Control-F7 changes Full
    /// Keyboard Access with the window key); its repeat, its key-up and
    /// another key do not.
    #[test]
    fn a_tab_key_down_reads_the_settings() {
        use winit::event::ElementState::{Pressed, Released};
        use winit::keyboard::{Key, NamedKey};
        let tab = Key::Named(NamedKey::Tab);
        assert!(tab_down(Pressed, false, &tab));
        assert!(!tab_down(Pressed, true, &tab), "a repeat");
        assert!(!tab_down(Released, false, &tab), "the key-up");
        assert!(!tab_down(Pressed, false, &Key::Named(NamedKey::Enter)));
        assert!(!tab_down(Pressed, false, &Key::Character("\t".into())));
    }

    /// The observer's track-click choice replaces the one the loop has and
    /// keeps Full Keyboard Access as the loop last took it, off here
    /// (F-978).
    #[test]
    fn the_observers_choice_keeps_the_rest() {
        let last = InputPreferences {
            scroll_track_jumps: false,
            full_keyboard_access: false,
        };
        assert_eq!(
            with_scroll_track_jumps(last, true),
            InputPreferences {
                scroll_track_jumps: true,
                full_keyboard_access: false,
            }
        );
        assert_eq!(with_scroll_track_jumps(last, false), last);
    }

    /// The renderer clears to the background as the palette holds it:
    /// linear and premultiplied.
    #[test]
    fn the_clear_colour_is_the_background_linear_and_premultiplied() {
        let clear = |color| {
            let wgpu::Color { r, g, b, a } = clear_colour(color);
            [r, g, b, a]
        };
        assert_eq!(clear(Color::rgb(0, 0, 0)), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(clear(Color::rgb(255, 255, 255)), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(clear(Color::rgba(255, 0, 0, 0)), [0.0; 4]);
        let [r, g, b, a] = clear(Color::rgba(255, 128, 0, 128));
        let half = 128.0 / 255.0;
        assert!((a - half).abs() < 1e-6, "{a}");
        assert!((r - half).abs() < 1e-6, "{r}");
        // sRGB 128 is linear 0.2158; premultiplied by the alpha.
        assert!((g - 0.215_861 * half).abs() < 1e-5, "{g}");
        assert_eq!(b, 0.0);
    }

    /// The drawable asks no usage but `RENDER_ATTACHMENT`, in the retained
    /// target's format, and the renderer clears to the background; the
    /// renderer's capacities pass through.
    #[test]
    fn a_window_draws_through_a_framebuffer_only_drawable() {
        let background = Color::rgb(30, 60, 90);
        let options = WindowOptions {
            background,
            capacity: RendererCapacity {
                max_quads: 1_234,
                ..RendererCapacity::default()
            },
            ..WindowOptions::default()
        };
        let (surface, renderer) = drawing_options(&options);
        assert_eq!(surface.extra_usages, wgpu::TextureUsages::empty());
        assert_eq!(surface.format, Some(RetainedTarget::FORMAT));
        assert_eq!(surface.background, background);
        assert_eq!(renderer.clear, clear_colour(background));
        assert_eq!(renderer.max_quads, 1_234, "the capacities pass through");
        assert_eq!(renderer.clear_slot, None, "a fixed background by default");
        assert_eq!(
            renderer,
            super::renderer(&options),
            "raised to hold the window's phases (renderer_config)"
        );
        let (_, slotted) = drawing_options(&WindowOptions {
            clear_slot: Some(1),
            ..options
        });
        assert_eq!(slotted.clear_slot, Some(1), "the clear slot passes through");
    }

    /// The core's viewport is the content in device pixels, at the
    /// window's scale.
    #[test]
    fn the_viewport_is_the_content_in_device_pixels() {
        assert_eq!(
            viewport(PhysicalSize::new(3024, 1964), 2.0),
            Viewport {
                width: 3024,
                height: 1964,
                scale: 2.0,
            }
        );
    }

    /// R7: `make_window_loop` (used by `App::open`) forwards an attached
    /// `CoreWindow::attach_timings` hub to `WindowLoop::with_timings` so
    /// presented frames commit into the ring.
    #[cfg(feature = "metrics")]
    #[test]
    fn an_attached_timings_hub_receives_committed_frames_from_make_window_loop() {
        use kui_frame::SlotOutcome;
        use kui_frame::link_thread::LinkControl;
        use kui_frame::timings::{FrameOutcome, timing_epoch};
        use kui_host::app::window_loop::Iteration;
        use kui_host::graphics::gpu_completion::{FrameGpuCost, GpuCostSample};
        use kui_host::graphics::surface::{DrawablePresented, Presentation};

        struct EmptyBody;
        impl Body for EmptyBody {}

        struct NoopLink;
        impl LinkControl for NoopLink {
            fn start(&self) {}
            fn stop(&self) {}
            fn arm_deadline(&self, _at: Instant) {}
            // No link thread and no hook: a mark has nowhere to go.
            fn arm_frame_start(&self, _at: Instant, _start: u64) {}
            fn disarm_deadline(&self) {}
            fn set_period(&self, _period: Duration) {}
        }

        struct FakePresent;
        impl Present for FakePresent {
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
                let now = Instant::now();
                Ok(Presentation {
                    encoded: now,
                    submitted: now,
                    ready: now,
                    present_called: now,
                    drawable_id: Some(1),
                    gpu_cost: GpuCostSample::Unmeasured,
                    gpu_newest: None,
                })
            }
            fn drop_acquired(&mut self) {}
            fn resize(&mut self, _width: u32, _height: u32) {}
            fn frame_latency(&self) -> u32 {
                1
            }
            fn gpu_done(&self) -> &[FrameGpuCost] {
                &[]
            }
            fn drain_presented(&mut self, _each: impl FnMut(DrawablePresented)) {}
        }

        timing_epoch();
        let wake = WakeSlot::new();
        let (_events_tx, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        let mut core = CoreWindow::new(
            Viewport {
                width: 800,
                height: 600,
                scale: 1.0,
            },
            &wake,
            Config::default(),
            |_| EmptyBody,
            None,
        );
        let timings = core.attach_timings(16);
        let mut window_loop = make_window_loop(WindowLoopParts {
            core,
            presenter: FakePresent,
            wake,
            events: events_rx,
            link: Box::new(NoopLink),
            period: Duration::from_millis(16),
            occluded: false,
            display: None,
            max_drawable_px: None,
            gpu_prewarm: GpuPrewarm::default(),
        });

        for _ in 0..8 {
            if window_loop.iterate() == Iteration::Park {
                break;
            }
        }
        assert!(
            timings.ring().total_committed() >= 1,
            "make_window_loop must wire attached timings hub into WindowLoop::with_timings"
        );
        let mut records = Vec::new();
        timings.ring().latest(4, &mut records);
        assert_eq!(records[0].outcome, FrameOutcome::Submitted);
    }

    /// The window's [`DeviceAccess`] submits through
    /// [`DeviceShared`] under its maintain lock and returns each submit's
    /// own, waitable [`wgpu::SubmissionIndex`]. Needs a device, not a window.
    #[test]
    fn device_access_submits_under_device_shared_and_returns_the_index() {
        let Ok(shared) = DeviceShared::new(&DeviceOptions::default()) else {
            return;
        };
        let access = device_access(&shared);
        let encode = || {
            shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default())
                .finish()
        };
        let first = (access.submit)(encode()).expect("a live device submits");
        let second = (access.submit)(encode()).expect("a live device submits");
        assert_ne!(format!("{first:?}"), format!("{second:?}"));
        // Up to a minute of the test's own running ([`crate::test_time::Running`]):
        // a stop of the test run while the GPU works counts little of it.
        let mut running = crate::test_time::Running::new();
        loop {
            match shared.wait(&second, Duration::ZERO) {
                Ok(()) => break,
                Err(wgpu::PollError::Timeout) if running.poll() < crate::test_time::NO_HURRY => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("the submitted index completes: {error}"),
            }
        }
    }

    /// F-841: a window left at its default gets a plain link, with no
    /// pre-warm built and no hook on it; one that asks (the control) gets a
    /// pre-warm. Needs a device, not a window.
    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_window_that_asks_gets_a_prewarm() {
        let Ok(shared) = DeviceShared::new(&DeviceOptions::default()) else {
            return;
        };
        let built = |gpu_prewarm| {
            let wake = WakeSlot::new();
            let sink = Arc::clone(&wake) as _;
            let source = kui_frame::DeadlineGrid::new(Duration::from_millis(16), sink);
            let (_link, prewarm) =
                register_link(Box::new(source), wake, gpu_prewarm, shared.queue());
            prewarm.is_some()
        };
        assert!(!built(WindowOptions::default().gpu_prewarm), "by default");
        assert!(built(GpuPrewarm::On), "asked for");
    }

    /// Wakes nothing: an executor whose passes a test runs itself.
    struct NoWake;

    impl ImeWake for NoWake {
        fn wake(&self) {}
    }

    /// Records its answer on a channel.
    struct Answer(mpsc::Sender<Result<kui_types::host::HostReply, kui_types::host::HostError>>);

    impl kui_types::host::ReplySink for Answer {
        fn reply(
            self: Box<Self>,
            result: Result<kui_types::host::HostReply, kui_types::host::HostError>,
        ) {
            let _ = self.0.send(result);
        }
    }

    /// A job for the worker (sent straight to it, as a worker service's
    /// request is routed), answered on `answers`.
    fn worker_job(
        answers: &mpsc::Sender<Result<kui_types::host::HostReply, kui_types::host::HostError>>,
    ) -> kui_types::host::HostJob {
        kui_types::host::HostJob::new(
            kui_types::host::OpenUrl::web("https://a.example").into(),
            Some(Box::new(Answer(answers.clone()))),
        )
    }

    /// An executor that answers every main job `Done` when a pass runs it
    /// (no test runs one) and every worker job `Done` on its thread.
    pub(super) fn exit_executor() -> Rc<ProcessExecutor> {
        ProcessExecutor::with_wake(
            Arc::new(NoWake),
            Box::new(|job: kui_types::host::HostJob| {
                job.answer(Ok(kui_types::host::HostReply::Done));
            }),
            Box::new(|job: kui_types::host::HostJob| {
                job.answer(Ok(kui_types::host::HostReply::Done));
            }),
        )
    }

    /// Why the run ends: among the routes of the lowest rank (a closed
    /// window, a quit, a signal) the first recorded wins (a quit asked
    /// while the closed window ends is still a closed window), a death
    /// overrides every route ([`rank`]'s precedence, the next test), and an
    /// exit no route recorded is AppKit's `terminate:`. A UI thread
    /// detached at the bound or panicked leaves an unclean close; a panic
    /// is also a death.
    #[test]
    fn the_first_route_names_the_exit_and_a_death_overrides_it() {
        let ending = Ending::default();
        assert_eq!(ending.reason(), ExitReason::Terminated);
        assert!(ending.clean);
        let mut ending = Ending::default();
        ending.record(ExitReason::WindowClosed);
        ending.record(ExitReason::Quit);
        ending.record(ExitReason::Signal);
        assert_eq!(ending.reason(), ExitReason::WindowClosed, "the first wins");
        ending.closed(UiThreadExit::Returned);
        assert!(ending.clean, "a thread that returned closed cleanly");
        ending.record(ExitReason::Died);
        assert_eq!(ending.reason(), ExitReason::Died, "a death overrides");
        ending.record(ExitReason::Quit);
        assert_eq!(ending.reason(), ExitReason::Died);
        let mut detached = Ending::default();
        detached.record(ExitReason::System);
        detached.closed(UiThreadExit::Detached);
        assert!(!detached.clean, "a detached thread may still be closing");
        assert_eq!(detached.reason(), ExitReason::System);
        let mut panicked = Ending::default();
        panicked.record(ExitReason::Quit);
        panicked.closed(UiThreadExit::Panicked);
        assert!(!panicked.clean);
        assert_eq!(panicked.reason(), ExitReason::Died);
    }

    /// The precedence: a death, then AppKit's `terminate:` (or a window
    /// that did not open), then the system's quit, then the first of the
    /// rest, whatever their order.
    #[test]
    fn a_death_then_a_terminate_then_the_system_override_the_first_route() {
        let ranked = [ExitReason::Died, ExitReason::Terminated, ExitReason::System];
        for (i, &high) in ranked.iter().enumerate() {
            for low in ranked[i + 1..].iter().copied().chain([
                ExitReason::WindowClosed,
                ExitReason::Quit,
                ExitReason::Signal,
            ]) {
                for order in [[high, low], [low, high]] {
                    let mut ending = Ending::default();
                    ending.record(order[0]);
                    ending.record(order[1]);
                    assert_eq!(ending.reason(), high, "{order:?}");
                }
            }
        }
        let mut ending = Ending::default();
        ending.record(ExitReason::System);
        ending.record(ExitReason::System);
        assert_eq!(ending.reason(), ExitReason::System);
        for order in [
            [ExitReason::NotOpened, ExitReason::System],
            [ExitReason::System, ExitReason::NotOpened],
        ] {
            let mut ending = Ending::default();
            ending.record(order[0]);
            ending.record(order[1]);
            assert_eq!(ending.reason(), ExitReason::NotOpened, "{order:?}");
        }
        for order in [
            [ExitReason::Died, ExitReason::NotOpened],
            [ExitReason::NotOpened, ExitReason::Died],
        ] {
            let mut ending = Ending::default();
            ending.record(order[0]);
            ending.record(order[1]);
            assert_eq!(ending.reason(), ExitReason::Died, "{order:?}");
        }
    }

    /// A foreign `terminate:` with the window open: AppKit closed the
    /// window first (a close recorded), and the loop's exit flag is not
    /// set, so the hook reads `Terminated`, and a panic in it is logged.
    /// The control: a loop KUI ended keeps the close and unwinds the
    /// panic.
    #[test]
    fn a_terminate_with_the_window_open_reads_terminated() {
        let mut ending = Ending::default();
        ending.record(ExitReason::WindowClosed);
        assert!(ending.loop_ends(false), "AppKit's terminate:");
        assert_eq!(ending.reason(), ExitReason::Terminated);
        let mut died = Ending::default();
        died.record(ExitReason::Died);
        assert!(died.loop_ends(false));
        assert_eq!(died.reason(), ExitReason::Died, "a death still wins");
        let mut control = Ending::default();
        control.record(ExitReason::WindowClosed);
        assert!(!control.loop_ends(true), "KUI ended it");
        assert_eq!(control.reason(), ExitReason::WindowClosed);

        let executor = exit_executor();
        let hook: ExitHook = Box::new(|_: &mut ExitCx<'_>| panic!("a planted hook panic"));
        end_run(&executor, Some(hook), ending, Duration::from_secs(2), true);
        let executor = exit_executor();
        let hook: ExitHook = Box::new(|_: &mut ExitCx<'_>| panic!("a planted hook panic"));
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            end_run(
                &executor,
                Some(hook),
                control,
                Duration::from_secs(2),
                false,
            );
        }));
        assert!(ran.is_err(), "the control: the panic went on");
    }

    /// A window that could not open leaves an unclean close: its root may
    /// have registered close handlers that never run.
    #[test]
    fn a_window_that_did_not_open_is_not_a_clean_close() {
        let mut ending = Ending::default();
        ending.not_opened();
        assert_eq!(ending.reason(), ExitReason::NotOpened);
        assert!(!ending.clean);
    }

    /// A panic in the exit hook still stops the worker (a worker request
    /// after it answers `Closed`), then goes on unwinding.
    #[test]
    fn a_panicking_hook_still_stops_the_worker() {
        use kui_types::host::HostError;

        let executor = exit_executor();
        let hook: ExitHook = Box::new(|_: &mut ExitCx<'_>| panic!("a planted hook panic"));
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // The worker-stop budget, a minute (no stop of the test run
            // shorter than that runs it out; the stop is due at once).
            end_run(
                &executor,
                Some(hook),
                Ending::default(),
                crate::test_time::NO_HURRY,
                false,
            );
        }));
        assert!(ran.is_err(), "the panic went on");
        let (after, after_rx) = mpsc::channel();
        JobRoute::worker(&**executor.seam(), worker_job(&after));
        assert_eq!(
            crate::test_time::recv(&after_rx, crate::test_time::NO_HURRY),
            Ok(Err(HostError::Closed)),
            "the worker stopped"
        );
    }

    /// A logout, a restart or a shutdown ends the run as the system's;
    /// the menu's Quit and a plain quit event as the user's.
    #[test]
    fn a_quit_request_names_its_reason() {
        assert_eq!(quit_reason(QuitKind::System), ExitReason::System);
        assert_eq!(quit_reason(QuitKind::Quit), ExitReason::Quit);
    }

    /// The run's last steps, in order: a main request still queued
    /// answers `Lost` before the hook, and one the hook asks answers
    /// `Closed` at once (the main thread is the one waiting); the worker
    /// still runs while the hook waits on it; after the hook it has
    /// stopped, and a worker request answers `Closed`. The hook gets the
    /// reason and the close's flag, once.
    #[test]
    fn the_exit_hook_runs_between_the_main_stop_and_the_worker_stop() {
        use kui_types::host::{Activate, HostError, HostReply, OpenUrl};

        let executor = exit_executor();
        let queued = executor.handle().request(Activate);
        let seam = Arc::clone(executor.seam());
        let (answers, answered) = mpsc::channel();
        let in_hook = answers.clone();
        let ran = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counted = Arc::clone(&ran);
        let hook: ExitHook = Box::new(move |cx: &mut ExitCx<'_>| {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(cx.reason(), ExitReason::Signal);
            assert!(!cx.closed_cleanly());
            assert_eq!(
                cx.wait(queued, Duration::ZERO),
                Some(Err(HostError::Lost)),
                "a main request queued before the stop answers Lost"
            );
            let late = cx.host().request(OpenUrl::web("https://a.example"));
            // A minute's bound that the answer, given at once, never uses.
            assert_eq!(
                cx.wait(late, crate::test_time::NO_HURRY),
                Some(Err(HostError::Closed)),
                "a main request in the hook answers Closed at once"
            );
            JobRoute::worker(&*seam, worker_job(&in_hook));
            assert_eq!(
                crate::test_time::recv(&answered, crate::test_time::NO_HURRY),
                Ok(Ok(HostReply::Done)),
                "the worker runs while the hook waits"
            );
        });
        let ending = Ending {
            reason: Some(ExitReason::Signal),
            clean: false,
        };
        end_run(
            &executor,
            Some(hook),
            ending,
            crate::test_time::NO_HURRY,
            false,
        );
        assert_eq!(ran.load(std::sync::atomic::Ordering::Relaxed), 1);
        let (after, after_rx) = mpsc::channel();
        JobRoute::worker(&**executor.seam(), worker_job(&after));
        assert_eq!(
            crate::test_time::recv(&after_rx, crate::test_time::NO_HURRY),
            Ok(Err(HostError::Closed)),
            "the worker stopped after the hook"
        );
        drop(answers);
    }

    /// The drain's budget (B6): what is left of the close's bound, read
    /// before the hook; a whole [`UI_THREAD_EXIT_TIMEOUT`] when no close
    /// recorded one; and never less than the floor: a bound already past
    /// (a UI thread detached at it), or nearly so (a close handler's late
    /// write), still gives the drain [`WORKER_DRAIN_FLOOR`].
    #[test]
    fn the_drain_gets_what_the_close_left_and_at_least_the_floor() {
        let now = Instant::now();
        assert_eq!(drain_budget(None, now), UI_THREAD_EXIT_TIMEOUT);
        let ms = Duration::from_millis;
        assert_eq!(drain_budget(Some(now + ms(200)), now), ms(200));
        assert_eq!(drain_budget(Some(now + ms(30)), now), WORKER_DRAIN_FLOOR);
        assert_eq!(drain_budget(Some(now), now), WORKER_DRAIN_FLOOR);
        assert_eq!(
            drain_budget(Some(now), now + ms(40)),
            WORKER_DRAIN_FLOOR,
            "a bound already past"
        );
    }

    /// The worker's drain after the hook (B6): worker requests the hook
    /// sends for their effect, without waiting, are all served by the time
    /// the run's last steps return, within what is left of the exit's
    /// budget. Past the budget, the one still queued answers `Lost` and the
    /// one running is detached, its answer still to come: with no budget at
    /// once, and with some when it runs out, never later by more than a
    /// scheduler's slack.
    ///
    /// The outcome rests on orderings, not times, so a loaded or stopped
    /// machine cannot change it: past the budget, the running job is held
    /// until the run's last steps have returned, so the other is still
    /// queued when the drain gives up, and a drain that waited for the held
    /// job would find the gate never opening (it gives up after `NO_HURRY`
    /// of counted time, so a run stopped while the job is held counts
    /// little of the stop, and the case fails rather than hangs). The
    /// finite budget is timed at least on the wall clock and at most in
    /// counted time ([`crate::test_time::counted`]). With a budget to
    /// spare, the jobs are not held and the budget is one only a drain that
    /// never ends reaches (a test run stopped for longer inside the drain's
    /// 120 ms still can); the jobs' 40 ms makes it likely, not certain, that
    /// the drain has work left to wait for.
    #[test]
    fn the_worker_drains_what_the_hook_sent_within_the_budget() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Condvar, Mutex};

        use kui_types::host::{HostError, HostReply};

        /// The longest any step here waits: only a drain or a job that
        /// never ends reaches it.
        const NO_HURRY: Duration = Duration::from_mins(1);

        /// A budget the drain runs out of while the first job is held.
        const SOME: Duration = Duration::from_millis(300);

        /// What a drain past [`SOME`] may take beyond it, in counted time:
        /// far past a loaded machine's scheduler, well short of a drain
        /// that waits for its jobs.
        const SLACK: Duration = Duration::from_secs(2);

        /// Where the jobs wait until the test opens it, for [`NO_HURRY`]
        /// of counted time at most ([`crate::test_time::Running`]: a run
        /// stopped while a job is held counts little of the stop).
        #[derive(Default)]
        struct Gate {
            open: Mutex<bool>,
            opened: Condvar,
            /// Set when a job gave up waiting.
            gave_up: AtomicBool,
        }

        impl Gate {
            fn open(&self) {
                *self.open.lock().expect("not poisoned") = true;
                self.opened.notify_all();
            }

            fn pass(&self) {
                let mut running = crate::test_time::Running::new();
                let mut open = self.open.lock().expect("not poisoned");
                while !*open {
                    if running.poll() >= NO_HURRY {
                        self.gave_up.store(true, Ordering::SeqCst);
                        return;
                    }
                    open = self
                        .opened
                        .wait_timeout(open, Duration::from_millis(10))
                        .expect("not poisoned")
                        .0;
                }
            }

            fn gave_up(&self) -> bool {
                self.gave_up.load(Ordering::SeqCst)
            }
        }

        /// Each job says it started, passes `gate`, takes 40 ms (so the
        /// drain has work to wait for), and answers `Done`.
        fn gated_executor(started: mpsc::Sender<()>, gate: Arc<Gate>) -> Rc<ProcessExecutor> {
            ProcessExecutor::with_wake(
                Arc::new(NoWake),
                Box::new(drop),
                Box::new(move |job: kui_types::host::HostJob| {
                    let _ = started.send(());
                    gate.pass();
                    thread::sleep(Duration::from_millis(40));
                    job.answer(Ok(HostReply::Done));
                }),
            )
        }
        for (count, left) in [(3, NO_HURRY), (2, Duration::ZERO), (2, SOME)] {
            let held = left != NO_HURRY;
            let gate = Arc::new(Gate::default());
            if !held {
                gate.open();
            }
            let (started_tx, started) = mpsc::channel();
            let executor = gated_executor(started_tx, Arc::clone(&gate));
            let seam = Arc::clone(executor.seam());
            let (answers, answered) = mpsc::channel();
            let hook: ExitHook = Box::new(move |_: &mut ExitCx<'_>| {
                for _ in 0..count {
                    JobRoute::worker(&*seam, worker_job(&answers));
                }
                // The first runs as the hook returns; the rest wait.
                crate::test_time::recv(&started, NO_HURRY).expect("it started");
            });
            let since = Instant::now();
            let ((), took) = crate::test_time::counted(|| {
                end_run(&executor, Some(hook), Ending::default(), left, false);
            });
            let wall = since.elapsed();
            if held {
                // The drain gave up with the first job still held.
                assert!(
                    !gate.gave_up(),
                    "{left:?}: the drain waited for the held job"
                );
                assert_eq!(
                    answered.try_recv(),
                    Ok(Err(HostError::Lost)),
                    "{left:?}: the queued one is lost"
                );
                gate.open();
                assert_eq!(
                    crate::test_time::recv(&answered, NO_HURRY),
                    Ok(Ok(HostReply::Done)),
                    "{left:?}: the running one ends"
                );
                assert!(
                    wall >= left,
                    "{left:?}: the drain used its budget: {wall:?}"
                );
                assert!(
                    took < left + SLACK,
                    "{left:?}: the drain overran its budget: {took:?} counted"
                );
            } else {
                let got: Vec<_> = answered.try_iter().collect();
                assert_eq!(
                    got,
                    [
                        Ok(HostReply::Done),
                        Ok(HostReply::Done),
                        Ok(HostReply::Done)
                    ],
                    "all served first"
                );
            }
        }
    }

    /// A close handler past the exit bound (host-seam note §3.3, risk
    /// 12): the UI thread is detached, and the hook runs while the handler
    /// still runs, told so by `closed_cleanly`. The control: a quick
    /// handler ends before the join, and the hook reads a clean close and
    /// the handler's work done.
    ///
    /// Orderings, not times: the slow handler is held until the hook has
    /// read (or the test unwinds), so no stop of the test run lets it
    /// finish first, and the control's join comes after the thread's exit
    /// notice, so it finds the thread ended and returns at once, however
    /// long a stop before it: in the control the exit bound never binds;
    /// the slow case is the one whose join runs it out.
    #[test]
    fn a_slow_close_handler_leaves_the_hook_an_unclean_close() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::test_time::{NO_HURRY, recv};

        for slow in [false, true] {
            let (release_tx, release) = mpsc::channel::<()>();
            let (exited_tx, exited) = mpsc::channel();
            let (entered_tx, entered) = mpsc::channel();
            let done = Arc::new(AtomicBool::new(false));
            let handler_done = Arc::clone(&done);
            let wake = WakeSlot::new();
            let mut core = CoreWindow::new(
                Viewport {
                    width: 100,
                    height: 100,
                    scale: 1.0,
                },
                &wake,
                Config::default(),
                move |cx: &mut SetupCx<'_>| {
                    cx.on_close(move |_| {
                        let _ = entered_tx.send(());
                        if slow {
                            let _ = release.recv();
                        }
                        handler_done.store(true, Ordering::SeqCst);
                    });
                },
                None,
            );
            let handle = UiThread {
                name: "kui-ui-close-test".to_owned(),
                on_exit: Some(Box::new(move || {
                    let _ = exited_tx.send(());
                })),
                on_death: None,
            }
            .spawn_with(wake, move || {
                <CoreWindow as UiCore<()>>::finish(&mut core);
            })
            .expect("spawn");
            recv(&entered, NO_HURRY).expect("the handler started");
            if !slow {
                recv(&exited, NO_HURRY).expect("the quick handler's thread ended");
            }
            let mut ending = Ending::default();
            ending.record(ExitReason::Quit);
            let exit = close_window(
                handle,
                Arc::new(()),
                UI_THREAD_EXIT_TIMEOUT,
                &mut ending,
                |_: &()| {},
            );
            let saw = Arc::new(std::sync::Mutex::new(None));
            let seen = Arc::clone(&saw);
            let hook: ExitHook = Box::new(move |cx: &mut ExitCx<'_>| {
                *seen.lock().expect("not poisoned") =
                    Some((cx.closed_cleanly(), done.load(Ordering::SeqCst)));
            });
            end_run(&exit_executor(), Some(hook), ending, Duration::ZERO, false);
            let saw = saw.lock().expect("not poisoned").take();
            let _ = release_tx.send(());
            if slow {
                assert_eq!(exit, UiThreadExit::Detached);
                assert_eq!(saw, Some((false, false)), "the handler still runs");
            } else {
                assert_eq!(exit, UiThreadExit::Returned);
                assert_eq!(saw, Some((true, true)), "the control");
            }
        }
    }
}
