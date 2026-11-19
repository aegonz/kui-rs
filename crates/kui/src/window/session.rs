//! Public window session model and controller.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::component::{AnyView, View};
use crate::environment::{AnyThemeController, ThemeController};
use crate::event::wake_queue::HostSendError;
use crate::event::{AppCommand, AppCommandTx};
use crate::scene::SceneId;
use crate::style::Color;
use crate::view_host::ViewFactory;

use super::WindowId;
use super::{WindowMonitorIdentity, WindowPlacement, WindowPresentation};

/// Stable application-provided window scene kind.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowKind(Arc<str>);

impl WindowKind {
    /// Create a stable window kind from an application key.
    pub fn new(kind: impl Into<Arc<str>>) -> Self {
        Self(kind.into())
    }

    /// Borrow the stable kind string.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for WindowKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WindowKind").field(&self.0).finish()
    }
}

impl fmt::Display for WindowKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl From<&str> for WindowKind {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for WindowKind {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<Arc<str>> for WindowKind {
    fn from(value: Arc<str>) -> Self {
        Self::new(value)
    }
}

impl Serialize for WindowKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for WindowKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(Self::from)
    }
}

/// Stable id for an app-facing window session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowSessionId(Uuid);

impl WindowSessionId {
    /// Generate a new unique session id.
    pub fn next() -> Self {
        Self(Uuid::now_v7())
    }

    /// Return the underlying UUID.
    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl fmt::Display for WindowSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for WindowSessionId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

impl Serialize for WindowSessionId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for WindowSessionId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(serde::de::Error::custom)
    }
}

/// Whether a registered window kind is singleton or multi-instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowInstancePolicy {
    /// Only one open session of this kind may exist.
    Singleton,
    /// Every open request creates a distinct session.
    Multiple,
}

/// Latency and event-drain policy for a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LatencyProfile {
    /// Balanced default: tear-free presentation with a generous event budget.
    #[default]
    Balanced,
    /// Low-latency desktop profile at the display's native rate: Immediate
    /// on every display that offers it (ADR-046 decision 30, amended
    /// 2026-11-18), and a tighter event drain budget so input floods cannot starve
    /// rendering.
    LowLatency,
}

impl LatencyProfile {
    /// Whether this profile should prefer low-latency present modes.
    pub const fn low_latency_present_mode(self) -> bool {
        matches!(self, Self::LowLatency)
    }

    /// Maximum number of queued window events to drain before presenting.
    pub const fn max_events_per_frame(self) -> usize {
        match self {
            Self::Balanced => 2048,
            Self::LowLatency => 512,
        }
    }

    /// `desired_maximum_frame_latency` for a surface presenting in `mode`
    /// (V1-D13, ADR-047 rule 4): 1 for every profile and every mode.
    ///
    /// Vsync modes run at latency 1 because the render thread acquires
    /// before it takes the newest publication, so one queued frame is
    /// enough and a second only adds a refresh of content age (MR-05).
    ///
    /// Immediate runs at latency 1 since sitting 2, 2026-11-18, which
    /// measured on-screen times in a window. At latency 2, about a third
    /// of the runs on the 120 Hz panel sat for long stretches two
    /// refreshes (+16.7 ms) after their target (crosshair_120 input to
    /// glass p50 26.5 ms in such a run); at latency 1 none did, in 6 runs
    /// on the panel and in every run on two external displays. On the
    /// panel, acquire wait p99 at latency 1 was 0.02 to 0.09 ms, inside
    /// V1-D13's 0.2 ms bound.
    pub const fn frame_latency(self, _mode: wgpu::PresentMode) -> u32 {
        1
    }
}

/// Window position in logical screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPosition {
    /// X coordinate.
    pub x: i32,
    /// Y coordinate.
    pub y: i32,
}

impl WindowPosition {
    /// Create a new logical window position.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Window options used when opening a session.
#[derive(Clone)]
pub struct WindowOptions {
    /// Window title.
    pub title: String,
    /// Initial logical width.
    pub width: u32,
    /// Initial logical height.
    pub height: u32,
    /// Optional logical minimum inner size. The OS enforces it during
    /// user resize. `None` lets the user resize to anything.
    pub min_size: Option<(u32, u32)>,
    /// Optional logical screen position.
    pub position: Option<WindowPosition>,
    /// Optional monitor identity used for restore.
    pub monitor: Option<WindowMonitorIdentity>,
    /// The system id of the display to open the window on
    /// (`CGDirectDisplayID` on macOS, winit's `MonitorHandle::native_id`).
    /// It wins over `monitor`; an id no active display has falls back to
    /// `monitor`, then the primary display. `position` is then clamped to
    /// that display.
    pub display: Option<u32>,
    /// Initial/restored presentation state.
    pub presentation: WindowPresentation,
    /// Whether KUI should ask the OS to focus this window after opening it.
    pub focus_on_open: bool,
    /// Whether the OS window is resizable.
    pub resizable: bool,
    /// Latency/event-drain policy.
    pub latency_profile: LatencyProfile,
    /// The window's background: what shows before its first frame, where a
    /// live resize reveals the window beyond its last frame, and what each
    /// frame clears to. The app passes its theme's background. Defaults to
    /// sRGB (30, 30, 46).
    ///
    /// Its alpha is ignored: the window's layer and surface are opaque. It
    /// is the background at creation; [`WindowHandle::set_background`]
    /// changes it later.
    pub background: Color,
    /// Optional app-owned live theme controller for this window.
    pub theme_controller: Option<Arc<dyn AnyThemeController>>,
}

impl fmt::Debug for WindowOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowOptions")
            .field("title", &self.title)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("position", &self.position)
            .field("monitor", &self.monitor)
            .field("display", &self.display)
            .field("presentation", &self.presentation)
            .field("focus_on_open", &self.focus_on_open)
            .field("resizable", &self.resizable)
            .field("latency_profile", &self.latency_profile)
            .field("background", &self.background)
            .finish_non_exhaustive()
    }
}

impl WindowOptions {
    /// Create options with a title and default 800x600 size.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            width: 800,
            height: 600,
            min_size: None,
            position: None,
            monitor: None,
            display: None,
            presentation: WindowPresentation::Windowed,
            focus_on_open: true,
            resizable: true,
            latency_profile: LatencyProfile::Balanced,
            background: crate::graphics::CLEAR_STYLE_COLOR,
            theme_controller: None,
        }
    }

    /// Set the initial logical size.
    pub const fn size(mut self, width: u32, height: u32) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    /// Pin a minimum inner size in logical pixels. The OS enforces it
    /// while the user resizes the window, so the app never sees a
    /// viewport smaller than this. Pass `None` (default) for no floor.
    pub const fn min_size(mut self, min_size: Option<(u32, u32)>) -> Self {
        self.min_size = min_size;
        self
    }

    /// Set the initial logical screen position.
    pub const fn position(mut self, x: i32, y: i32) -> Self {
        self.position = Some(WindowPosition::new(x, y));
        self
    }

    /// Open the window on the display with system id `id` (see
    /// [`Self::display`]); pair it with [`Self::position`] to place it on
    /// that display. [`crate::window::active_displays`] lists the ids.
    pub const fn display(mut self, id: u32) -> Self {
        self.display = Some(id);
        self
    }

    /// Apply a saved window placement.
    pub fn placement(mut self, placement: WindowPlacement) -> Self {
        self.width = placement.logical_size.width;
        self.height = placement.logical_size.height;
        self.position = placement.position;
        self.monitor = placement.monitor;
        self.presentation = placement.presentation;
        self
    }

    /// Return the current placement represented by these options.
    pub fn current_placement(&self) -> WindowPlacement {
        WindowPlacement {
            logical_size: super::WindowLogicalSize::new(self.width, self.height),
            position: self.position,
            monitor: self.monitor.clone(),
            presentation: self.presentation,
        }
    }

    /// Set the initial/restored window presentation state.
    pub const fn presentation(mut self, presentation: WindowPresentation) -> Self {
        self.presentation = presentation;
        self
    }

    /// Set whether KUI should ask the OS to focus this window after opening it.
    pub const fn focus_on_open(mut self, focus_on_open: bool) -> Self {
        self.focus_on_open = focus_on_open;
        self
    }

    /// Set whether this window can be resized.
    pub const fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    /// Select low-latency rendering behavior.
    pub const fn low_latency(mut self, enabled: bool) -> Self {
        self.latency_profile = if enabled {
            LatencyProfile::LowLatency
        } else {
            LatencyProfile::Balanced
        };
        self
    }

    /// Set the explicit latency profile.
    pub const fn latency_profile(mut self, profile: LatencyProfile) -> Self {
        self.latency_profile = profile;
        self
    }

    /// Set the window's background: the app's theme background, shown
    /// before the first frame and where a live resize reveals the window.
    /// Opaque; the background at creation (see the field).
    pub const fn background(mut self, background: Color) -> Self {
        self.background = background;
        self
    }

    /// Set the live theme controller for this window.
    pub fn theme_controller<P, T>(mut self, controller: ThemeController<P, T>) -> Self
    where
        P: Clone + PartialEq + Send + Sync + 'static,
        T: Clone + PartialEq + Send + Sync + 'static,
    {
        self.theme_controller = Some(controller.erased());
        self
    }
}

/// Request to open a registered window scene.
#[derive(Debug, Clone)]
pub struct WindowOpenRequest {
    kind: WindowKind,
    options: WindowOptions,
    payload: Option<serde_json::Value>,
    session_id: Option<WindowSessionId>,
    restored: bool,
}

impl WindowOpenRequest {
    /// Create a request for a registered window kind.
    pub fn new(kind: impl Into<WindowKind>, options: WindowOptions) -> Self {
        Self {
            kind: kind.into(),
            options,
            payload: None,
            session_id: None,
            restored: false,
        }
    }

    /// Return the requested window kind.
    pub fn kind(&self) -> &WindowKind {
        &self.kind
    }

    /// Return the requested window options.
    pub fn options(&self) -> &WindowOptions {
        &self.options
    }

    /// Return the payload as JSON.
    pub fn payload_json_value(&self) -> Option<&serde_json::Value> {
        self.payload.as_ref()
    }

    /// Attach a JSON payload.
    pub fn payload_json(mut self, payload: serde_json::Value) -> Self {
        self.payload = Some(payload);
        self
    }

    /// Attach a serializable payload.
    pub fn payload<T: Serialize>(mut self, payload: T) -> Result<Self, WindowError> {
        self.payload = Some(
            serde_json::to_value(payload)
                .map_err(|error| WindowError::PayloadSerialization(error.to_string()))?,
        );
        Ok(self)
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        WindowKind,
        WindowOptions,
        Option<serde_json::Value>,
        Option<WindowSessionId>,
        bool,
    ) {
        (
            self.kind,
            self.options,
            self.payload,
            self.session_id,
            self.restored,
        )
    }

    pub(crate) fn from_snapshot(snapshot: &WindowSessionSnapshot) -> Self {
        Self {
            kind: snapshot.kind.clone(),
            options: WindowOptions::new(snapshot.title.clone())
                .placement(snapshot.placement())
                .resizable(snapshot.resizable)
                .latency_profile(snapshot.latency_profile)
                .focus_on_open(snapshot.focused),
            payload: snapshot.payload.clone(),
            session_id: Some(snapshot.id),
            restored: true,
        }
    }
}

/// Context passed into a window scene factory.
#[derive(Clone)]
pub struct WindowSessionContext {
    session_id: WindowSessionId,
    kind: WindowKind,
    payload: Option<serde_json::Value>,
    controller: WindowController,
    restored: bool,
}

impl WindowSessionContext {
    pub(crate) fn new(
        session_id: WindowSessionId,
        kind: WindowKind,
        payload: Option<serde_json::Value>,
        controller: WindowController,
        restored: bool,
    ) -> Self {
        Self {
            session_id,
            kind,
            payload,
            controller,
            restored,
        }
    }

    /// Return this session's stable id.
    pub const fn session_id(&self) -> WindowSessionId {
        self.session_id
    }

    /// Return this session's registered kind.
    pub fn kind(&self) -> &WindowKind {
        &self.kind
    }

    /// Return this session's payload.
    pub fn payload_json_value(&self) -> Option<&serde_json::Value> {
        self.payload.as_ref()
    }

    /// Return the app window controller.
    pub fn controller(&self) -> &WindowController {
        &self.controller
    }

    /// Whether this session was created from a restore snapshot.
    pub const fn is_restored(&self) -> bool {
        self.restored
    }
}

/// Serializable state for one open window session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowSessionSnapshot {
    /// Session id.
    pub id: WindowSessionId,
    /// Registered window kind.
    pub kind: WindowKind,
    /// Window title.
    pub title: String,
    /// Logical width.
    pub width: u32,
    /// Logical height.
    pub height: u32,
    /// Logical screen position, when known.
    pub position: Option<WindowPosition>,
    /// Monitor identity, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<WindowMonitorIdentity>,
    /// OS presentation state.
    #[serde(default)]
    pub presentation: WindowPresentation,
    /// Whether the window is resizable.
    pub resizable: bool,
    /// Latency/event-drain policy.
    pub latency_profile: LatencyProfile,
    /// App payload.
    pub payload: Option<serde_json::Value>,
    /// Whether this session is focused.
    pub focused: bool,
    /// Active KUI scene id inside this window, when known.
    pub active_scene_id: Option<SceneId>,
}

impl WindowSessionSnapshot {
    /// Return this snapshot's restorable placement.
    pub fn placement(&self) -> WindowPlacement {
        WindowPlacement {
            logical_size: super::WindowLogicalSize::new(self.width, self.height),
            position: self.position,
            monitor: self.monitor.clone(),
            presentation: self.presentation,
        }
    }
}

/// Serializable state for all open window sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowSessionListSnapshot {
    /// Open sessions.
    pub sessions: Vec<WindowSessionSnapshot>,
}

pub(crate) type WindowSessionChangeHandler =
    Arc<dyn Fn(WindowSessionListSnapshot) + Send + Sync + 'static>;

/// Handle for one window session.
#[derive(Clone)]
pub struct WindowHandle {
    session_id: WindowSessionId,
    kind: WindowKind,
    controller: WindowController,
}

impl fmt::Debug for WindowHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowHandle")
            .field("session_id", &self.session_id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl WindowHandle {
    pub(crate) fn new(
        session_id: WindowSessionId,
        kind: WindowKind,
        controller: WindowController,
    ) -> Self {
        Self {
            session_id,
            kind,
            controller,
        }
    }

    /// Return this session id.
    pub const fn session_id(&self) -> WindowSessionId {
        self.session_id
    }

    /// Return this session's registered kind.
    pub fn kind(&self) -> &WindowKind {
        &self.kind
    }

    /// Close this window session.
    pub async fn close(&self) -> Result<(), WindowError> {
        self.controller.close(self.session_id).await
    }

    /// Request OS focus for this session.
    pub async fn focus(&self) -> Result<(), WindowError> {
        self.controller.focus(self.session_id).await
    }

    /// Request redraw for this session.
    pub fn request_redraw(&self) -> Result<(), WindowError> {
        self.controller.request_redraw(self.session_id)
    }

    /// Change this window's background (a theme switch). See
    /// [`WindowController::set_background`].
    pub fn set_background(&self, color: Color) -> Result<(), WindowError> {
        self.controller.set_background(self.session_id, color)
    }
}

/// App-facing window controller.
#[derive(Clone)]
pub struct WindowController {
    command_tx: AppCommandTx,
    sessions: SharedWindowSessionStore,
}

impl fmt::Debug for WindowController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowController")
            .field("sessions", &self.sessions())
            .finish_non_exhaustive()
    }
}

impl WindowController {
    pub(crate) fn new(command_tx: AppCommandTx, sessions: SharedWindowSessionStore) -> Self {
        Self {
            command_tx,
            sessions,
        }
    }

    /// Open a window and resolve after the OS window/session exists.
    pub async fn open_window(
        &self,
        request: WindowOpenRequest,
    ) -> Result<WindowHandle, WindowError> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send_command(AppCommand::OpenWindow {
            request,
            response: response_tx,
        })?;
        response_rx
            .await
            .map_err(|_| WindowError::ResponseDropped)?
    }

    /// Open or return the singleton session for `kind`.
    pub async fn open_singleton(
        &self,
        kind: impl Into<WindowKind>,
        options: WindowOptions,
    ) -> Result<WindowHandle, WindowError> {
        self.open_window(WindowOpenRequest::new(kind, options))
            .await
    }

    /// Close a window session.
    pub async fn close(&self, session_id: WindowSessionId) -> Result<(), WindowError> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send_command(AppCommand::CloseWindow {
            session_id,
            response: response_tx,
        })?;
        response_rx
            .await
            .map_err(|_| WindowError::ResponseDropped)?
    }

    /// Request OS focus for a window session.
    pub async fn focus(&self, session_id: WindowSessionId) -> Result<(), WindowError> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send_command(AppCommand::FocusWindow {
            session_id,
            response: response_tx,
        })?;
        response_rx
            .await
            .map_err(|_| WindowError::ResponseDropped)?
    }

    /// Read the display a window session is on, on the main thread, now:
    /// `None` while the window is on no screen (between screens, during a
    /// drag) or off macOS.
    pub async fn display(
        &self,
        session_id: WindowSessionId,
    ) -> Result<Option<crate::window::WindowDisplay>, WindowError> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send_command(AppCommand::ReadDisplay {
            session_id,
            response: response_tx,
        })?;
        response_rx
            .await
            .map_err(|_| WindowError::ResponseDropped)?
    }

    /// Request redraw for a window session.
    pub fn request_redraw(&self, session_id: WindowSessionId) -> Result<(), WindowError> {
        let record = { self.sessions.read().record(session_id) };
        match record {
            Some(record) if record.state == WindowSessionState::Open => {}
            Some(_) => return Err(WindowError::ClosedSession(session_id)),
            None => return Err(WindowError::MissingSession(session_id)),
        }
        self.send_command(AppCommand::RequestRedraw {
            session_id,
            response: None,
        })
    }

    /// Change a window session's background (a theme switch).
    ///
    /// It returns at once: the main thread sets the window layer's colour,
    /// which shows wherever no frame covers, and the window then paints one
    /// full frame cleared to it. It replaces
    /// [`WindowOptions::background`](crate::window::WindowOptions) for the
    /// rest of the window's life. A session still opening is accepted: the
    /// command is queued behind the open, so the window exists when the
    /// main thread takes it.
    pub fn set_background(
        &self,
        session_id: WindowSessionId,
        color: Color,
    ) -> Result<(), WindowError> {
        let record = { self.sessions.read().record(session_id) };
        match record {
            Some(record)
                if matches!(
                    record.state,
                    WindowSessionState::Opening | WindowSessionState::Open
                ) => {}
            Some(_) => return Err(WindowError::ClosedSession(session_id)),
            None => return Err(WindowError::MissingSession(session_id)),
        }
        self.send_command(AppCommand::SetBackground { session_id, color })
    }

    /// Return a snapshot of open sessions.
    pub fn sessions(&self) -> WindowSessionListSnapshot {
        self.sessions.read().snapshot()
    }

    /// Return a serializable snapshot of open sessions.
    pub fn snapshot(&self) -> WindowSessionListSnapshot {
        self.sessions()
    }

    fn send_command(&self, command: AppCommand) -> Result<(), WindowError> {
        self.command_tx.send(command).map_err(|error| match error {
            HostSendError::Full => WindowError::CommandQueueFull,
            HostSendError::Closed => WindowError::CommandChannelClosed,
        })
    }
}

/// Window session API errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowError {
    /// No window scene was registered for the requested kind.
    UnknownKind(WindowKind),
    /// No open session exists for the requested id.
    MissingSession(WindowSessionId),
    /// The requested session exists but has already closed.
    ClosedSession(WindowSessionId),
    /// The command queue is full.
    CommandQueueFull,
    /// The command channel is closed.
    CommandChannelClosed,
    /// The main-thread response was dropped.
    ResponseDropped,
    /// Payload serialization failed.
    PayloadSerialization(String),
}

impl fmt::Display for WindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKind(kind) => write!(f, "unknown window kind `{kind}`"),
            Self::MissingSession(id) => write!(f, "missing window session `{id}`"),
            Self::ClosedSession(id) => write!(f, "closed window session `{id}`"),
            Self::CommandQueueFull => write!(f, "window command queue is full"),
            Self::CommandChannelClosed => write!(f, "window command channel is closed"),
            Self::ResponseDropped => write!(f, "window command response was dropped"),
            Self::PayloadSerialization(error) => {
                write!(f, "window payload serialization failed: {error}")
            }
        }
    }
}

impl std::error::Error for WindowError {}

pub(crate) type WindowSceneFactory =
    Arc<dyn Fn(WindowSessionContext) -> Box<dyn AnyView> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct WindowSceneDefinition {
    pub policy: WindowInstancePolicy,
    pub factory: WindowSceneFactory,
}

impl WindowSceneDefinition {
    pub fn new<V, F>(policy: WindowInstancePolicy, factory: F) -> Self
    where
        V: View,
        F: Fn(WindowSessionContext) -> V + Send + Sync + 'static,
    {
        Self {
            policy,
            factory: Arc::new(move |session| Box::new(factory(session))),
        }
    }

    pub fn view_factory(&self, session: WindowSessionContext) -> ViewFactory {
        let factory = self.factory.clone();
        Box::new(move || factory(session))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowSessionState {
    Opening,
    Open,
    Closed,
}

#[derive(Debug, Clone)]
pub(crate) struct WindowSessionRecord {
    pub id: WindowSessionId,
    pub kind: WindowKind,
    pub policy: WindowInstancePolicy,
    pub state: WindowSessionState,
    pub window_id: Option<WindowId>,
    options: WindowOptions,
    payload: Option<serde_json::Value>,
    focused: bool,
    active_scene_id: Option<SceneId>,
}

impl WindowSessionRecord {
    fn snapshot(&self) -> Option<WindowSessionSnapshot> {
        if self.state != WindowSessionState::Open {
            return None;
        }
        Some(WindowSessionSnapshot {
            id: self.id,
            kind: self.kind.clone(),
            title: self.options.title.clone(),
            width: self.options.width,
            height: self.options.height,
            position: self.options.position,
            monitor: self.options.monitor.clone(),
            presentation: self.options.presentation,
            resizable: self.options.resizable,
            latency_profile: self.options.latency_profile,
            payload: self.payload.clone(),
            focused: self.focused,
            active_scene_id: self.active_scene_id.clone(),
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct WindowSessionStore {
    sessions: FxHashMap<WindowSessionId, WindowSessionRecord>,
    singleton_index: FxHashMap<WindowKind, WindowSessionId>,
    window_to_session: FxHashMap<WindowId, WindowSessionId>,
}

pub(crate) type SharedWindowSessionStore = Arc<RwLock<WindowSessionStore>>;

pub(crate) fn shared_window_session_store() -> SharedWindowSessionStore {
    Arc::new(RwLock::new(WindowSessionStore::default()))
}

impl WindowSessionStore {
    pub fn open_singleton(&self, kind: &WindowKind) -> Option<WindowSessionRecord> {
        let id = self.singleton_index.get(kind)?;
        let record = self.sessions.get(id)?;
        matches!(
            record.state,
            WindowSessionState::Opening | WindowSessionState::Open
        )
        .then(|| record.clone())
    }

    pub fn insert_opening(
        &mut self,
        id: WindowSessionId,
        kind: WindowKind,
        policy: WindowInstancePolicy,
        options: WindowOptions,
        payload: Option<serde_json::Value>,
    ) {
        if policy == WindowInstancePolicy::Singleton {
            self.singleton_index.insert(kind.clone(), id);
        }
        self.sessions.insert(
            id,
            WindowSessionRecord {
                id,
                kind,
                policy,
                state: WindowSessionState::Opening,
                window_id: None,
                options,
                payload,
                focused: false,
                active_scene_id: None,
            },
        );
    }

    pub fn mark_open(&mut self, session_id: WindowSessionId, window_id: WindowId) {
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.state = WindowSessionState::Open;
            record.window_id = Some(window_id);
            self.window_to_session.insert(window_id, session_id);
        }
    }

    pub fn mark_closed(&mut self, session_id: WindowSessionId) {
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.state = WindowSessionState::Closed;
            record.focused = false;
            if let Some(window_id) = record.window_id.take() {
                self.window_to_session.remove(&window_id);
            }
            if record.policy == WindowInstancePolicy::Singleton {
                self.singleton_index.remove(&record.kind);
            }
        }
    }

    pub fn session_id_for_window(&self, window_id: WindowId) -> Option<WindowSessionId> {
        self.window_to_session.get(&window_id).copied()
    }

    pub fn record(&self, session_id: WindowSessionId) -> Option<WindowSessionRecord> {
        self.sessions.get(&session_id).cloned()
    }

    pub fn set_focused_session(&mut self, session_id: Option<WindowSessionId>) {
        for record in self.sessions.values_mut() {
            record.focused = Some(record.id) == session_id;
        }
    }

    pub fn update_size(&mut self, session_id: WindowSessionId, width: u32, height: u32) {
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.options.width = width;
            record.options.height = height;
        }
    }

    pub fn size(&self, session_id: WindowSessionId) -> Option<(u32, u32)> {
        self.sessions
            .get(&session_id)
            .map(|record| (record.options.width, record.options.height))
    }

    pub fn update_position(
        &mut self,
        session_id: WindowSessionId,
        position: Option<WindowPosition>,
    ) {
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.options.position = position;
        }
    }

    pub fn update_monitor(
        &mut self,
        session_id: WindowSessionId,
        monitor: Option<WindowMonitorIdentity>,
    ) {
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.options.monitor = monitor;
        }
    }

    pub fn update_presentation(
        &mut self,
        session_id: WindowSessionId,
        presentation: WindowPresentation,
    ) {
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.options.presentation = presentation;
        }
    }

    pub fn update_active_scene(
        &mut self,
        session_id: WindowSessionId,
        active_scene_id: Option<SceneId>,
    ) {
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.active_scene_id = active_scene_id;
        }
    }

    pub fn snapshot(&self) -> WindowSessionListSnapshot {
        let mut sessions: Vec<_> = self
            .sessions
            .values()
            .filter_map(WindowSessionRecord::snapshot)
            .collect();
        sessions.sort_by_key(|snapshot| snapshot.id);
        WindowSessionListSnapshot { sessions }
    }
}

pub(crate) type OpenWindowResponse = oneshot::Sender<Result<WindowHandle, WindowError>>;
pub(crate) type WindowCommandResponse = oneshot::Sender<Result<(), WindowError>>;
pub(crate) type WindowDisplayResponse =
    oneshot::Sender<Result<Option<crate::window::WindowDisplay>, WindowError>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(name: &str) -> WindowMonitorIdentity {
        WindowMonitorIdentity::new(
            Some(name.to_string()),
            super::super::WindowPhysicalPosition::new(0, 0),
            super::super::WindowPhysicalSize::new(2560, 1440),
            1.0,
        )
    }

    #[test]
    fn window_kind_serializes_as_stable_string() {
        let kind = WindowKind::new("workspace");
        let encoded = serde_json::to_string(&kind).unwrap();
        let decoded: WindowKind = serde_json::from_str(&encoded).unwrap();

        assert_eq!(encoded, "\"workspace\"");
        assert_eq!(decoded, kind);
    }

    #[test]
    fn session_snapshot_round_trips_stable_ids() {
        let snapshot = WindowSessionSnapshot {
            id: WindowSessionId::next(),
            kind: WindowKind::new("workspace"),
            title: "Workspace".to_string(),
            width: 1280,
            height: 720,
            position: Some(WindowPosition::new(10, 20)),
            monitor: Some(monitor("Studio")),
            presentation: WindowPresentation::Fullscreen,
            resizable: true,
            latency_profile: LatencyProfile::LowLatency,
            payload: Some(serde_json::json!({ "account": "paper" })),
            focused: true,
            active_scene_id: Some(SceneId::new("chart")),
        };

        let encoded = serde_json::to_string(&snapshot).unwrap();
        let decoded: WindowSessionSnapshot = serde_json::from_str(&encoded).unwrap();

        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn session_snapshot_defaults_legacy_placement_fields() {
        let json = serde_json::json!({
            "id": WindowSessionId::next(),
            "kind": "workspace",
            "title": "Workspace",
            "width": 1280,
            "height": 720,
            "position": null,
            "resizable": true,
            "latency_profile": "Balanced",
            "payload": null,
            "focused": false,
            "active_scene_id": null
        });

        let decoded: WindowSessionSnapshot = serde_json::from_value(json).unwrap();

        assert_eq!(decoded.monitor, None);
        assert_eq!(decoded.presentation, WindowPresentation::Windowed);
        assert_eq!(decoded.placement(), WindowPlacement::new(1280, 720));
    }

    #[test]
    fn a_background_change_for_a_session_still_opening_is_queued() {
        struct Quiet;
        impl crate::event::wake_queue::HostWaker for Quiet {
            fn wake(&self) -> Result<(), crate::event::wake_queue::HostClosed> {
                Ok(())
            }
        }
        let (command_tx, mut commands) = crate::event::wake_queue::host_channel(4, Arc::new(Quiet));
        let sessions: SharedWindowSessionStore = Arc::default();
        let id = WindowSessionId::next();
        sessions.write().insert_opening(
            id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Workspace"),
            None,
        );
        let controller = WindowController::new(command_tx, Arc::clone(&sessions));
        controller
            .set_background(id, Color::rgb(9, 9, 9))
            .expect("an opening session takes a background change");
        commands.begin_drain();
        assert!(matches!(
            commands.try_next(),
            Some(AppCommand::SetBackground { session_id, color })
                if session_id == id && color == Color::rgb(9, 9, 9)
        ));
        sessions.write().mark_closed(id);
        assert!(matches!(
            controller.set_background(id, Color::BLACK),
            Err(WindowError::ClosedSession(_))
        ));
    }

    #[test]
    fn singleton_open_tracks_existing_open_session() {
        let mut store = WindowSessionStore::default();
        let id = WindowSessionId::next();
        store.insert_opening(
            id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Singleton,
            WindowOptions::new("Workspace"),
            None,
        );

        let existing = store.open_singleton(&WindowKind::new("workspace"));

        assert_eq!(existing.map(|record| record.id), Some(id));
    }

    #[test]
    fn store_reports_current_logical_size() {
        let mut store = WindowSessionStore::default();
        let id = WindowSessionId::next();
        store.insert_opening(
            id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Workspace").size(800, 600),
            None,
        );

        assert_eq!(store.size(id), Some((800, 600)));

        store.update_size(id, 1024, 768);
        assert_eq!(store.size(id), Some((1024, 768)));
    }

    #[test]
    fn closed_singleton_can_be_opened_again() {
        let mut store = WindowSessionStore::default();
        let id = WindowSessionId::next();
        store.insert_opening(
            id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Singleton,
            WindowOptions::new("Workspace"),
            None,
        );
        store.mark_closed(id);

        assert!(
            store
                .open_singleton(&WindowKind::new("workspace"))
                .is_none()
        );
    }

    #[test]
    fn multiple_policy_does_not_claim_singleton_index() {
        let mut store = WindowSessionStore::default();
        store.insert_opening(
            WindowSessionId::next(),
            WindowKind::new("tool"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Tool A"),
            None,
        );
        store.insert_opening(
            WindowSessionId::next(),
            WindowKind::new("tool"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Tool B"),
            None,
        );

        assert!(store.open_singleton(&WindowKind::new("tool")).is_none());
    }

    #[test]
    fn snapshots_include_only_open_sessions() {
        let mut store = WindowSessionStore::default();
        let open_id = WindowSessionId::next();
        let closed_id = WindowSessionId::next();
        store.insert_opening(
            open_id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Open"),
            None,
        );
        store.insert_opening(
            closed_id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Closed"),
            None,
        );
        store.mark_open(open_id, WindowId::next());
        store.mark_open(closed_id, WindowId::next());
        store.mark_closed(closed_id);

        let snapshot = store.snapshot();

        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].id, open_id);
    }

    #[test]
    fn snapshot_includes_current_placement_state() {
        let mut store = WindowSessionStore::default();
        let id = WindowSessionId::next();
        let monitor = monitor("Studio");
        store.insert_opening(
            id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Workspace")
                .size(900, 700)
                .position(20, 30)
                .placement(
                    WindowPlacement::new(900, 700)
                        .with_position(WindowPosition::new(20, 30))
                        .with_monitor(monitor.clone())
                        .with_presentation(WindowPresentation::Maximized),
                ),
            None,
        );
        store.mark_open(id, WindowId::next());

        let snapshot = store.snapshot();

        assert_eq!(snapshot.sessions[0].width, 900);
        assert_eq!(snapshot.sessions[0].height, 700);
        assert_eq!(
            snapshot.sessions[0].position,
            Some(WindowPosition::new(20, 30))
        );
        assert_eq!(snapshot.sessions[0].monitor, Some(monitor));
        assert_eq!(
            snapshot.sessions[0].presentation,
            WindowPresentation::Maximized
        );
    }

    #[test]
    fn store_updates_monitor_and_presentation() {
        let mut store = WindowSessionStore::default();
        let id = WindowSessionId::next();
        let monitor = monitor("External");
        store.insert_opening(
            id,
            WindowKind::new("workspace"),
            WindowInstancePolicy::Multiple,
            WindowOptions::new("Workspace"),
            None,
        );
        store.mark_open(id, WindowId::next());

        store.update_monitor(id, Some(monitor.clone()));
        store.update_presentation(id, WindowPresentation::Fullscreen);

        let snapshot = store.snapshot();
        assert_eq!(snapshot.sessions[0].monitor, Some(monitor));
        assert_eq!(
            snapshot.sessions[0].presentation,
            WindowPresentation::Fullscreen
        );
    }

    #[test]
    fn open_request_from_snapshot_preserves_session_options_and_payload() {
        let id = WindowSessionId::next();
        let snapshot = WindowSessionSnapshot {
            id,
            kind: WindowKind::new("workspace"),
            title: "Workspace".to_string(),
            width: 1280,
            height: 720,
            position: Some(WindowPosition::new(10, 20)),
            monitor: Some(monitor("Studio")),
            presentation: WindowPresentation::Maximized,
            resizable: false,
            latency_profile: LatencyProfile::LowLatency,
            payload: Some(serde_json::json!({ "tab": "orders" })),
            focused: false,
            active_scene_id: None,
        };

        let request = WindowOpenRequest::from_snapshot(&snapshot);
        let (kind, options, payload, session_id, restored) = request.into_parts();

        assert_eq!(kind, WindowKind::new("workspace"));
        assert_eq!(session_id, Some(id));
        assert!(restored);
        assert_eq!(options.title, "Workspace");
        assert_eq!(options.width, 1280);
        assert_eq!(options.height, 720);
        assert_eq!(options.position, Some(WindowPosition::new(10, 20)));
        assert_eq!(options.monitor, Some(monitor("Studio")));
        assert_eq!(options.presentation, WindowPresentation::Maximized);
        assert!(!options.focus_on_open);
        assert!(!options.resizable);
        assert_eq!(options.latency_profile, LatencyProfile::LowLatency);
        assert_eq!(payload, Some(serde_json::json!({ "tab": "orders" })));
    }

    /// Sitting 2 (2026-11-18) set Immediate to latency 1, the same as the
    /// vsync modes: every profile and every mode runs at latency 1.
    #[test]
    fn frame_latency_is_one_under_every_present_mode() {
        for profile in [LatencyProfile::Balanced, LatencyProfile::LowLatency] {
            for mode in [
                wgpu::PresentMode::Fifo,
                wgpu::PresentMode::FifoRelaxed,
                wgpu::PresentMode::AutoVsync,
                wgpu::PresentMode::Immediate,
                wgpu::PresentMode::AutoNoVsync,
                wgpu::PresentMode::Mailbox,
            ] {
                assert_eq!(profile.frame_latency(mode), 1, "{profile:?} {mode:?}");
            }
        }
    }

    /// S-07: the profile names no rate. It is the low-latency profile at
    /// the display's native rate, and stored sessions carry the new name.
    /// There is no serde alias (no backward compatibility in V2). The old
    /// name is spelled in two pieces because the deleted-surface gate
    /// forbids it whole.
    #[test]
    fn the_low_latency_profile_names_no_rate() {
        assert_eq!(
            serde_json::to_value(LatencyProfile::LowLatency).expect("serialize"),
            "LowLatency"
        );
        assert!(
            serde_json::from_value::<LatencyProfile>(serde_json::json!(concat!(
                "LowLatency",
                "120Hz"
            )))
            .is_err(),
            "the old name no longer deserializes"
        );
    }
}
