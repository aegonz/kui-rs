//! Layout types and constraints for the component system.
//!
//! This module provides the foundational types for layout calculations:
//!
//! - **Geometry**: [`Point`], [`Size`], [`Rect`] for spatial calculations
//! - **Transforms**: [`Transform2D`] for 2D affine transformations
//! - **Alignment**: [`Alignment`], [`HorizontalAlignment`], [`VerticalAlignment`] for positioning
//! - **Custom Guides**: [`GuideValue`] for custom alignment guide positions
//! - **Layout Direction**: [`LayoutDirection`] for LTR/RTL support
//! - **Legacy Alignment**: [`Align`], [`Align2`] (use new types for new code)
//! - **Spacing**: [`EdgeInsets`] for padding and margins
//! - **Corners**: [`CornerRadii`] for border radius
//! - **Constraints**: [`BoxConstraints`], [`SizeConstraint`], [`Flexibility`] for layout
//!
//! # Example
//!
//! ```
//! use kui::layout::{Point, Size, Rect, Alignment, EdgeInsets, BoxConstraints};
//!
//! // Create a rectangle
//! let rect = Rect::from_xywh(10.0, 20.0, 100.0, 50.0);
//!
//! // Get the center point
//! let center = rect.center();
//!
//! // Align a smaller size within the rectangle using new Alignment type
//! let inner = Alignment::CENTER.align_rect(Size::new(20.0, 20.0), rect);
//!
//! // Inset by padding
//! let padded = rect.inset(EdgeInsets::all(5.0));
//!
//! // Layout constraints: clamp a desired size into a loose box
//! let constraints = BoxConstraints::loose(Size::new(300.0, 200.0));
//! let resolved = constraints.constrain(Size::new(400.0, 100.0));
//! assert_eq!(resolved, Size::new(300.0, 100.0));
//! ```

mod alignment;
mod box_constraints;
mod breakpoint;
mod constraints;
mod flex;
mod overflow_sink;
pub(crate) mod owner;
pub mod protocol;
mod size_class;
mod transform;
mod types;
mod viewport;

/// The single-pass layout child API (defined beside `LayoutContext`).
pub use crate::component::context::LayoutCtx;
pub use alignment::{
    Alignment, AlignmentID, CustomAlignment, GuideValue, HorizontalAlignment, LayoutDirection,
    VerticalAlignment, ViewDimensions,
};
pub use box_constraints::BoxConstraints;
pub use breakpoint::{Breakpoint, ResponsiveValue};
pub use constraints::{Axis, Flexibility, SizeConstraint};
pub use flex::{
    AlignContent, AlignItems, FlexDirection, FlexItemStyle, FlexWrap, JustifyContent, Length,
};
pub(crate) use overflow_sink::record_overflow;
pub use overflow_sink::{
    LayoutOverflowEvent, OverflowSinkGuard, drain_layout_overflows, install_overflow_sink,
    peek_layout_overflow_count,
};
pub use owner::LayoutOwner;
pub use protocol::{Layout, SizingMode, Subviews, resolve_sizing_mode};
pub use size_class::{SizeClass, SizeClassAware};
pub use transform::Transform2D;
pub use types::{Align, Align2, CornerRadii, EdgeInsets, Point, Rect, Size};
pub use viewport::{CullStats, Viewport};
