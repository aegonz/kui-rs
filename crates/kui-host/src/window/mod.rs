//! Window identity, its display, its presentation, the system's chrome over
//! a full-screen window and the OS color scheme.

pub mod color_scheme;
pub mod display_info;
pub mod full_screen_chrome;
pub mod id;
pub mod presentation;

pub use color_scheme::{
    SystemAppearance, SystemColorScheme, SystemPreferencesObserver, system_low_power,
    system_reduce_motion,
};
pub use full_screen_chrome::{ChromeCounts, FullScreenChrome};
pub use id::WindowId;
pub use presentation::WindowPresentation;
