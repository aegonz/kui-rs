//! OS services the app thread calls: the clipboard, the event clock,
//! vsync-source selection and window activity.

pub mod clipboard;
#[doc(hidden)]
pub mod event_clock;
#[doc(hidden)]
pub mod vsync_select;
#[doc(hidden)]
pub mod window_activity;
