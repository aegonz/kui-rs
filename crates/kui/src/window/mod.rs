//! Window session management and configuration.
//!
//! Public window APIs are session-first. Applications register reusable window
//! scene kinds, open initial/session windows by kind, and use
//! [`WindowController`] for dynamic lifecycle control. OS-window identifiers and
//! the winit routing registry stay internal implementation details.
//!
//! # Architecture
//!
//! Each open session has:
//! - Stable [`WindowSessionId`] for app-facing lifecycle and snapshots
//! - Registered [`WindowKind`] for scene construction
//! - [`WindowSurface`](crate::graphics::WindowSurface) for GPU rendering
//! - Event stream for input handling
//!
//! # Example
//!
//! ```ignore
//! use kui::{App, Empty, WindowInstancePolicy, WindowKind, WindowOpenRequest, WindowOptions};
//!
//! let main = WindowKind::new("main");
//! App::new()
//!     .window_scene(main.clone(), WindowInstancePolicy::Singleton, |_session| Empty)
//!     .open_initial_window(WindowOpenRequest::new(
//!         main,
//!         WindowOptions::new("Main Window").size(1280, 720),
//!     ))
//!     .run();
//! ```

mod display_info;
mod focus;
mod id;
mod manager;
mod placement;
mod session;

#[cfg(any(test, feature = "testing"))]
pub(crate) mod injector;

pub use display_info::DisplayInfo;
#[expect(
    unused_imports,
    reason = "the window host does not re-derive the present mode from the cached display yet"
)]
pub(crate) use display_info::{
    PresentCaps, cache_display_info, next_present_caps, reread_display_caps,
};
pub use focus::{GlobalFocusedElement, current_window_session, focused_element_globally};
pub(crate) use focus::{clear_window_focus_state, set_current_window, set_focused_element};
pub(crate) use id::WindowId;
#[cfg(any(test, feature = "testing"))]
pub use injector::{InjectError, NativeResize, WindowInjector, window_injector};
pub(crate) use manager::{WindowEntry, WindowManager};
pub use placement::{
    WindowLogicalSize, WindowMonitorIdentity, WindowPhysicalPosition, WindowPhysicalSize,
    WindowPlacement, WindowPresentation,
};
pub use session::{
    LatencyProfile, WindowController, WindowError, WindowHandle, WindowInstancePolicy, WindowKind,
    WindowOpenRequest, WindowOptions, WindowPosition, WindowSessionContext, WindowSessionId,
    WindowSessionListSnapshot, WindowSessionSnapshot,
};
pub(crate) use session::{
    OpenWindowResponse, SharedWindowSessionStore, WindowCommandResponse, WindowSceneDefinition,
    WindowSessionChangeHandler, WindowSessionState, shared_window_session_store,
};
