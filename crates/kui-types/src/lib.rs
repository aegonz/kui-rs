//! KUI's plain value types, shared by `kui`, `kui-text` and the crates
//! built beside them.
//!
//! The crate holds values with no behaviour beyond their own arithmetic.
//! It must never depend on another KUI crate, the view tree, winit or
//! wgpu; the one exception is `Color::to_wgpu`, behind the `wgpu` feature
//! that only `kui` turns on.

mod color;
mod frame_path;
mod geometry;

pub use color::{Color, srgb_to_linear};
pub use frame_path::{FramePath, FramePathScope};
pub use geometry::{Align, Align2, CornerRadii, EdgeInsets, Point, Rect, Size};
