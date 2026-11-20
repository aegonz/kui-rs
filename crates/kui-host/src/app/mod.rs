//! The window's frame loop and the OS services around it.
//!
//! The loop ([`window_loop::WindowLoop`]) and its UI-core seam, the frame
//! thread, the wake slot, host calls, the clipboard, the event clock,
//! vsync-source selection and window activity.

pub mod clipboard;
#[doc(hidden)]
pub mod event_clock;
pub mod host_calls;
#[cfg(any(test, feature = "testing"))]
pub mod stub_core;
pub mod ui_thread;
#[doc(hidden)]
pub mod vsync_select;
pub mod wake;
#[doc(hidden)]
pub mod window_activity;
pub mod window_loop;
