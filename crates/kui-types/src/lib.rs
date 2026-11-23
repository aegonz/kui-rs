//! KUI's plain value types, shared by the core, the records, the renderer
//! and its pixel oracle, the text engine, the host and the app.
//!
//! The crate holds geometry (`Point`, `Size`, `Rect`, insets, radii and
//! alignment) and `Color` with its colour-space arithmetic, all values
//! with no behaviour beyond their own arithmetic, plus `FramePath`, the
//! thread mark that says which half of a frame the calling thread runs and
//! that the cold-path counters read, and the subpixel rule a glyph's raster
//! key and its draw share ([`subpixel_split`]). Layout policy is the core's
//! (`kui-core`), not this crate's. It never depends on another KUI crate,
//! winit or wgpu; kui-core's `tests/dependency_gate.rs` checks that and
//! holds its direct dependencies to a reviewed list.

mod color;
mod frame_path;
mod geometry;
mod subpixel;

pub use color::{Color, srgb_to_linear};
pub use frame_path::{FramePath, FramePathScope};
pub use geometry::{Align, Align2, CornerRadii, EdgeInsets, Point, Rect, Size};
pub use subpixel::{SUBPIXEL_BINS, subpixel_split};
