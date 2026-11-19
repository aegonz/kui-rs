//! Fixed scenes, timing and allocation counts for KUI's renderer.
//!
//! Everything runs headless, into a retained texture: no surface and no
//! window.
//!
//! - [`alloc`]: the counting allocator, split by the renderer's regions.
//! - [`scenes`]: the fixed scenes and the deltas that drive them.
//! - [`acceptance`]: the renderer's acceptance run over the quad scenes.
#![deny(unsafe_code)]

pub mod acceptance;
pub mod alloc;
pub mod scenes;
