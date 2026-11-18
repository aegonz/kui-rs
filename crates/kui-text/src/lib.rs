//! KUI's text engine.
//!
//! It owns font loading and the font system, shaping and line layout
//! through cosmic-text, the shaped-text cache that layout, damage and the
//! renderer look text up in, text measurement, the CPU glyph raster cache,
//! and the text style those take.
//!
//! It must never depend on `kui`, the view tree, the renderer, wgpu, winit
//! or a window. The GPU glyph atlas, glyph uploads, text vertices and the
//! text views stay in `kui`, which re-exports this crate's public API under
//! `kui::text` and `kui::style`.

mod style;

pub use style::{FontStyle, FontWeight, TextDecoration, TextOverflow, TextShaping, TextStyle};
