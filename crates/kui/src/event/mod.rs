//! Event system for communication between threads.
//!
//! This module defines the event types and channel infrastructure between
//! the main winit thread, each window's UI thread and the async tokio
//! runtime.
//!
//! # Architecture: Control Plane + Data Plane
//!
//! Communication is split into two layers for parallel window processing:
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                         Main Thread (winit)                              │
//! │                                                                          │
//! │   ┌─────────┐  ┌─────────┐  ┌─────────┐                                 │
//! │   │Window 1 │  │Window 2 │  │Window 3 │                                 │
//! │   └────┬────┘  └────┬────┘  └────┬────┘                                 │
//! │        │            │            │                                       │
//! │        ▼            ▼            ▼                                       │
//! │   ┌─────────┐  ┌─────────┐  ┌─────────┐    ┌──────────────────────┐     │
//! │   │Channel 1│  │Channel 2│  │Channel 3│    │   Control Channel    │     │
//! │   │(events) │  │(events) │  │(events) │    │ (lifecycle/commands) │     │
//! │   └────┬────┘  └────┬────┘  └────┬────┘    └──────────┬───────────┘     │
//! └────────┼────────────┼────────────┼───────────────────┼──────────────────┘
//!          │            │            │                   │
//!          ▼            ▼            ▼                   ▼
//!     ┌─────────┐  ┌─────────┐  ┌─────────┐    ┌──────────────────────┐
//!     │UI thread│  │UI thread│  │UI thread│    │   Control Task       │
//!     │(window) │  │(window) │  │(window) │    │ (spawn/cleanup)      │
//!     └─────────┘  └─────────┘  └─────────┘    └──────────────────────┘
//!          one std::thread per window           Async Runtime (tokio)
//! ```
//!
//! # Control Plane
//!
//! App-level lifecycle events ([`AppControlEvent`]):
//! - Window created (with its per-window channel receiver)
//! - Window closed
//! - Application exiting
//!
//! Commands from async to main ([`AppCommand`]):
//! - Open window session
//! - Close window
//! - Focus window
//! - Request redraw
//! - Session state updates
//!
//! # Data Plane
//!
//! Per-window input events ([`WindowEvent`]):
//! - Mouse events (move, click, scroll)
//! - Keyboard events (press, release)
//! - Resize events
//! - Host-classified direct-wheel and OS-momentum sequences
//!
//! ## Breaking Host API: `WheelSequence`
//!
//! `WindowEvent::WheelSequence` is an intentional breaking addition to the
//! host-facing API. External embedders with exhaustive `WindowEvent` matches
//! must handle the new variant and dispatch it through
//! `ViewContainer::handle_wheel_sequence_input`. Component-facing pointer
//! signal and gesture APIs are unchanged; the host envelope is unwrapped
//! before component dispatch.
//!
//! Each window has its own channel, allowing parallel processing.
//! No `WindowId` needed in events - implicit from which channel.
//!
//! # Thread Safety
//!
//! Communication uses KUI-owned bounded MPSC wrappers backed by non-blocking
//! sends. Events and commands are moved (not shared) between threads, avoiding
//! broad synchronization overhead while keeping memory growth bounded.

pub mod channel;
mod coalescing;
pub mod dispatch_stage;
#[cfg(feature = "testing")]
pub mod wake_queue;
#[cfg(not(feature = "testing"))]
pub(crate) mod wake_queue;

pub(crate) use channel::MOMENTUM_PHASE_HANDOFF_WINDOW;
pub(crate) use channel::{
    AppCommandTx, AppControlEvent, ControlChannelsTx, QueueWaker, create_control_channels,
    create_window_channel,
};
pub use channel::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind, WindowEvent, WindowEventRx, WindowEventTx, WindowGeometry,
};
pub(crate) use coalescing::{CoalescedWindowEventDrain, EventDrainStats};
pub use dispatch_stage::{DISPATCH_ORDER, EventDispatchStage};
/// What `try_recv` on a window channel reports. This is tokio's enum,
/// re-exported so the frame loop's files name no `tokio::` path
/// (`render_cadence_gate::the_frame_path_never_awaits`). That gate forbids
/// waits, not tokio types: `try_recv` is synchronous and takes only the
/// queue's std mutex.
pub(crate) use tokio::sync::mpsc::error::TryRecvError;

use std::time::Duration;

use crate::scene::SceneId;
use crate::window::{
    OpenWindowResponse, WindowCommandResponse, WindowDisplayResponse, WindowOpenRequest,
    WindowSessionId,
};
use accesskit::TreeUpdate;

/// Commands sent from the async runtime to the main winit thread.
///
/// `AppCommand` represents requests from the async runtime that require
/// execution on the main thread. These are action requests that the
/// main thread will execute.
///
/// # Command Categories
///
/// | Category | Commands | Description |
/// |----------|----------|-------------|
/// | Window | `OpenWindow`, `CloseWindow`, `FocusWindow` | Window lifecycle |
/// | Rendering | `RequestRedraw` | Trigger repaint |
/// | Session | `UpdateSessionState` | Window-task session metadata |
/// | Display | `NativePeriodChanged` | A window's display changed mode |
/// | Display | `ReadDisplay` | Read the display a window is on |
///
/// # Execution
///
/// Every send wakes the winit host (H01), which drains the queue in
/// `user_event`. `about_to_wait` drains it too, so a command never waits
/// for an unrelated OS event.
///
/// # Example
///
/// ```ignore
/// // Window lifecycle commands are issued through WindowController.
/// ```
pub(crate) enum AppCommand {
    /// Request to open a registered window session.
    OpenWindow {
        /// Session open request.
        request: WindowOpenRequest,
        /// Completion channel resolved after the OS window has been created,
        /// or immediately when a singleton already exists.
        response: OpenWindowResponse,
    },

    /// Request to close a specific window session.
    CloseWindow {
        /// Session to close.
        session_id: WindowSessionId,
        /// Completion channel resolved after the session has been removed.
        response: WindowCommandResponse,
    },

    /// Request OS focus for a specific window session.
    FocusWindow {
        /// Session to focus.
        session_id: WindowSessionId,
        /// Completion channel resolved after focus has been requested.
        response: WindowCommandResponse,
    },

    /// Read the display a window session is on.
    ReadDisplay {
        /// Session whose display to read.
        session_id: WindowSessionId,
        /// Completion channel resolved with the display, read on the main
        /// thread.
        response: WindowDisplayResponse,
    },

    /// Request a window session to redraw.
    RequestRedraw {
        /// Session to redraw.
        session_id: WindowSessionId,
        /// Optional acknowledgement for internal tests and control paths.
        response: Option<WindowCommandResponse>,
    },

    /// Change a window session's background (a theme switch).
    SetBackground {
        /// Session whose background changes.
        session_id: WindowSessionId,
        /// The new background colour.
        color: crate::style::Color,
    },

    /// Apply an AccessKit tree update for a window.
    AccessibilityUpdate {
        /// The window session whose accessibility tree changed.
        session_id: WindowSessionId,
        /// The tree update to send to the platform accessibility adapter.
        update: TreeUpdate,
    },

    /// Update session metadata owned by the window task.
    UpdateSessionState {
        /// Session whose contextual state changed.
        session_id: WindowSessionId,
        /// Active scene inside the window, or `None` for implicit root scene.
        active_scene_id: Option<SceneId>,
    },

    /// The window's link ticks at a native period other than the one its
    /// display was last read at: the display changed mode, which winit
    /// reports with no event (S-05). The host re-reads the display into
    /// the window's cache.
    NativePeriodChanged {
        /// The window whose display changed mode.
        session_id: WindowSessionId,
        /// The native period the link now ticks at.
        native_period: Duration,
    },
}

impl std::fmt::Debug for AppCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpenWindow { request, .. } => f
                .debug_struct("OpenWindow")
                .field("kind", request.kind())
                .field("options", request.options())
                .finish_non_exhaustive(),
            Self::CloseWindow { session_id, .. } => f
                .debug_struct("CloseWindow")
                .field("session_id", session_id)
                .finish_non_exhaustive(),
            Self::FocusWindow { session_id, .. } => f
                .debug_struct("FocusWindow")
                .field("session_id", session_id)
                .finish_non_exhaustive(),
            Self::ReadDisplay { session_id, .. } => f
                .debug_struct("ReadDisplay")
                .field("session_id", session_id)
                .finish_non_exhaustive(),
            Self::RequestRedraw { session_id, .. } => f
                .debug_struct("RequestRedraw")
                .field("session_id", session_id)
                .finish_non_exhaustive(),
            Self::SetBackground { session_id, color } => f
                .debug_struct("SetBackground")
                .field("session_id", session_id)
                .field("color", color)
                .finish(),
            Self::AccessibilityUpdate { session_id, .. } => f
                .debug_struct("AccessibilityUpdate")
                .field("session_id", session_id)
                .finish_non_exhaustive(),
            Self::UpdateSessionState {
                session_id,
                active_scene_id,
            } => f
                .debug_struct("UpdateSessionState")
                .field("session_id", session_id)
                .field("active_scene_id", active_scene_id)
                .finish(),
            Self::NativePeriodChanged {
                session_id,
                native_period,
            } => f
                .debug_struct("NativePeriodChanged")
                .field("session_id", session_id)
                .field("native_period", native_period)
                .finish(),
        }
    }
}
