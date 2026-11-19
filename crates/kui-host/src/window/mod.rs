//! Window identity, the scene id and the OS color scheme.

pub mod color_scheme;
pub mod id;
pub mod scene;

pub use color_scheme::SystemColorScheme;
pub use id::WindowId;
pub use scene::SceneId;
