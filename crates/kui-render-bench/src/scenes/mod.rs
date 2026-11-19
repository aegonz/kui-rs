//! The fixed scenes the renderer is measured on, and the `--scene`
//! registry.
//!
//! Each scene module lists its entries in a `SCENES` slice and [`all`] joins
//! them, so a new scene (R2a's lines, the mixed scene) adds its module and
//! one line here; the harness does not change.

use crate::harness::SceneEntry;

pub mod quads;
pub mod synthetic;

/// Every registered scene.
pub fn all() -> impl Iterator<Item = &'static SceneEntry> {
    synthetic::SCENES.iter()
}

/// The scene called `name`.
pub fn find(name: &str) -> Option<&'static SceneEntry> {
    all().find(|entry| entry.name == name)
}
