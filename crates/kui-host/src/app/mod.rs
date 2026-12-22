//! The window's frame loop and the OS services around it.
//!
//! The loop ([`window_loop::WindowLoop`]) and its UI-core seam, the frame
//! thread, the wake slot, the frame thread's wait for the pacer's present
//! call ([`pace_wait`]), the drawables after a rest ([`rest_drawables`]),
//! host calls and the alert sound they ask for (`alert`, macOS, played off
//! the main thread), the host seam's executors ([`host_seam`]; with
//! `testing`, its fake host and the Keychain's fake), the clipboard, the
//! menu bar ([`menu`]), the chords its live menu holds ([`menu_chords`])
//! and how the view fires them ([`menu_fire`], a dev switch), the OS's
//! quit requests ([`quit`]) and the quit signals ([`signals`]), the app
//! event route (links with the app's URL schemes and opened files:
//! [`app_events`]), the app going to the background ([`background`]),
//! the app's identity and data folder ([`identity`]), the live locale
//! route ([`locale_route`]: the reader thread that reads the user's locale
//! facts, at the start and when they may have moved; on macOS, with
//! `locale_os`'s reads, and `wall_timer`'s timer at the day's end),
//! the event clock, the input translator
//! ([`translate`]), the text client's snapshot slot ([`ime_slot`]) and
//! its answers on the main thread ([`ime_overlay`]), and vsync-source
//! selection.
//! With `testing`, the stub core and a driver that steps the loop with no
//! window (`headless`).

#[cfg(target_os = "macos")]
pub(crate) mod alert;
pub mod app_events;
pub mod background;
pub mod clipboard;
#[doc(hidden)]
pub mod event_clock;
#[cfg(any(test, feature = "testing"))]
pub mod headless;
pub mod host_calls;
pub mod host_seam;
mod host_worker;
pub mod identity;
pub mod ime_overlay;
pub mod ime_slot;
mod job_queue;
#[cfg(feature = "metrics")]
mod job_times;
#[cfg(target_os = "macos")]
pub mod locale_os;
pub mod locale_route;
#[cfg(target_os = "macos")]
pub mod locale_source;
#[cfg(any(test, feature = "testing"))]
mod memory_keychain;
pub mod menu;
pub mod menu_chords;
pub mod menu_fire;
pub mod menu_titles;
pub mod pace_wait;
pub mod quit;
pub mod rest_drawables;
#[cfg(any(test, feature = "testing"))]
mod scripted_panels;
mod services;
pub mod signals;
#[cfg(any(test, feature = "testing"))]
pub mod stub_core;
pub mod translate;
pub mod ui_thread;
#[doc(hidden)]
pub mod vsync_select;
pub mod wake;
#[cfg(target_os = "macos")]
mod wall_timer;
pub mod window_loop;
