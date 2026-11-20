//! Window identity, the scene id and the OS color scheme.

pub mod active_displays;
pub mod color_scheme;
pub mod display_info;
pub mod id;
#[cfg(any(test, feature = "testing"))]
pub mod injector;
pub mod manager;
pub mod placement;
pub mod scene;

pub use color_scheme::SystemColorScheme;
pub use id::WindowId;
pub use scene::SceneId;
