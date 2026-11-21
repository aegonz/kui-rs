//! Window identity, its display, its presentation and the OS color scheme.

pub mod color_scheme;
pub mod display_info;
pub mod id;
pub mod presentation;

pub use color_scheme::SystemColorScheme;
pub use id::WindowId;
pub use presentation::WindowPresentation;
