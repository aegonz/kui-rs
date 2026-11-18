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
pub mod overflow_sink;

pub use color::Color;
pub use frame_path::{FramePath, FramePathScope};
pub use geometry::{Align, Align2, CornerRadii, EdgeInsets, Point, Rect, Size};
pub use overflow_sink::{
    LayoutOverflowEvent, OverflowSinkGuard, drain_layout_overflows, install_overflow_sink,
    peek_layout_overflow_count,
};

/// Items `kui` needs across the crate boundary. Not part of the stable API:
/// they may change or go without notice.
#[doc(hidden)]
pub mod internal {
    pub use crate::color::srgb_to_linear;
    pub use crate::overflow_sink::record_overflow;
}
