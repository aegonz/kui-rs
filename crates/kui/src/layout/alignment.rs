//! SwiftUI-style alignment guide system.
//!
//! This module provides alignment types that match SwiftUI's semantics:
//! - [`HorizontalAlignment`]: Leading, Center, Trailing
//! - [`VerticalAlignment`]: Top, Center, Bottom, FirstTextBaseline, LastTextBaseline
//! - [`Alignment`]: Combined horizontal and vertical alignment
//! - [`ViewDimensions`]: Size info for computing alignment guide values
//! - [`GuideValue`]: Custom alignment guide value specification
//! - [`LayoutDirection`]: LTR/RTL text direction for Leading/Trailing

use super::{Align2, Rect, Size};
use std::any::TypeId;
use std::fmt;
use std::hash::{Hash, Hasher};

/// Specifies a custom alignment guide value.
///
/// Used with alignment guide modifiers to customize where alignment guides
/// are positioned for a specific view.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum GuideValue {
    /// Use the default guide calculation for this alignment.
    #[default]
    Default,
    /// Absolute offset from the view's origin (in points).
    Absolute(f32),
    /// Fraction of the view's dimension (0.0 = origin, 1.0 = full size).
    Fraction(f32),
    /// Offset from the default guide position.
    Offset(f32),
}

impl GuideValue {
    /// Compute the actual guide value given the default value and dimension.
    ///
    /// # Arguments
    /// * `default` - The default guide value for this alignment
    /// * `dimension` - The width or height of the view (depending on alignment axis)
    #[inline]
    pub fn resolve(&self, default: f32, dimension: f32) -> f32 {
        match self {
            Self::Default => default,
            Self::Absolute(v) => *v,
            Self::Fraction(f) => dimension * f,
            Self::Offset(o) => default + o,
        }
    }
}

/// Convenience conversions for GuideValue.
impl From<f32> for GuideValue {
    /// Create an absolute guide value from a float.
    fn from(value: f32) -> Self {
        Self::Absolute(value)
    }
}

/// Defines a custom alignment guide value.
///
/// Implement this trait to create a new alignment guide that can be used in
/// [`HorizontalAlignment::custom`] or [`VerticalAlignment::custom`].
pub trait AlignmentID: 'static {
    /// Returns the default guide offset from the view's origin.
    fn default_value(context: &ViewDimensions) -> f32;
}

/// A custom alignment guide identified by a type.
#[derive(Clone, Copy)]
pub struct CustomAlignment {
    id: TypeId,
    default_value: fn(&ViewDimensions) -> f32,
}

impl CustomAlignment {
    /// Create a custom alignment from an [`AlignmentID`] implementation.
    pub fn new<T: AlignmentID>() -> Self {
        Self {
            id: TypeId::of::<T>(),
            default_value: T::default_value,
        }
    }

    /// Get the default guide value for this custom alignment.
    #[inline]
    pub fn guide_value(&self, dims: &ViewDimensions) -> f32 {
        (self.default_value)(dims)
    }
}

impl PartialEq for CustomAlignment {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for CustomAlignment {}

impl Hash for CustomAlignment {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for CustomAlignment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomAlignment")
            .field("id", &self.id)
            .finish()
    }
}

/// Layout direction for text and UI elements.
///
/// Affects how Leading and Trailing alignments are resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LayoutDirection {
    /// Left-to-right layout (English, etc.)
    #[default]
    LeftToRight,
    /// Right-to-left layout (Arabic, Hebrew, etc.)
    RightToLeft,
}

/// View dimensions for computing alignment guides.
///
/// Provides the size of a view for alignment guide calculations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewDimensions {
    pub width: f32,
    pub height: f32,
}

impl ViewDimensions {
    /// Create new dimensions with explicit width and height.
    #[inline]
    pub fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    /// Create dimensions from a Size.
    #[inline]
    pub fn from_size(size: Size) -> Self {
        Self {
            width: size.width,
            height: size.height,
        }
    }
}

impl From<Size> for ViewDimensions {
    fn from(size: Size) -> Self {
        Self::from_size(size)
    }
}

impl ViewDimensions {
    /// Get the guide value for a horizontal alignment.
    ///
    /// Convenience method equivalent to `align.guide_value(self)`.
    #[inline]
    pub fn horizontal_guide(&self, align: HorizontalAlignment) -> f32 {
        align.guide_value(self)
    }

    /// Get the guide value for a vertical alignment.
    ///
    /// Convenience method equivalent to `align.guide_value(self)`.
    #[inline]
    pub fn vertical_guide(&self, align: VerticalAlignment) -> f32 {
        align.guide_value(self)
    }

    /// Get the guide value for a horizontal alignment with RTL support.
    #[inline]
    pub fn horizontal_guide_rtl(
        &self,
        align: HorizontalAlignment,
        direction: LayoutDirection,
    ) -> f32 {
        align.guide_value_rtl(self, direction)
    }
}

/// Horizontal alignment for positioning views.
///
/// Used by VStack to align children along the horizontal axis,
/// and combined with VerticalAlignment in the Alignment type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HorizontalAlignment {
    /// Align to the leading edge (left in LTR languages).
    Leading,
    /// Align to the horizontal center.
    #[default]
    Center,
    /// Align to the trailing edge (right in LTR languages).
    Trailing,
    /// Custom alignment guide.
    Custom(CustomAlignment),
}

impl HorizontalAlignment {
    /// Create a custom alignment guide backed by an [`AlignmentID`].
    #[inline]
    pub fn custom<T: AlignmentID>() -> Self {
        Self::Custom(CustomAlignment::new::<T>())
    }

    /// Get the guide value for this alignment given view dimensions.
    ///
    /// Returns the x-coordinate offset from the view's origin where
    /// the alignment guide is located.
    ///
    /// Note: This method assumes left-to-right layout. Use `guide_value_rtl`
    /// for proper RTL support.
    #[inline]
    pub fn guide_value(&self, dims: &ViewDimensions) -> f32 {
        match self {
            Self::Leading => 0.0,
            Self::Center => dims.width / 2.0,
            Self::Trailing => dims.width,
            Self::Custom(custom) => custom.guide_value(dims),
        }
    }

    /// Get the guide value respecting layout direction.
    ///
    /// In LTR layout, Leading = left edge, Trailing = right edge.
    /// In RTL layout, Leading = right edge, Trailing = left edge.
    #[inline]
    pub fn guide_value_rtl(&self, dims: &ViewDimensions, direction: LayoutDirection) -> f32 {
        match (self, direction) {
            (Self::Leading, LayoutDirection::LeftToRight) => 0.0,
            (Self::Leading, LayoutDirection::RightToLeft) => dims.width,
            (Self::Trailing, LayoutDirection::LeftToRight) => dims.width,
            (Self::Trailing, LayoutDirection::RightToLeft) => 0.0,
            (Self::Center, _) => dims.width / 2.0,
            (Self::Custom(custom), LayoutDirection::LeftToRight) => custom.guide_value(dims),
            (Self::Custom(custom), LayoutDirection::RightToLeft) => {
                dims.width - custom.guide_value(dims)
            }
        }
    }
}

/// Vertical alignment for positioning views.
///
/// Used by HStack to align children along the vertical axis,
/// and combined with HorizontalAlignment in the Alignment type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VerticalAlignment {
    /// Align to the top edge.
    Top,
    /// Align to the vertical center.
    #[default]
    Center,
    /// Align to the bottom edge.
    Bottom,
    /// Align to the first text baseline.
    /// Falls back to Top for views without text.
    FirstTextBaseline,
    /// Align to the last text baseline.
    /// Falls back to Bottom for views without text.
    LastTextBaseline,
    /// Custom alignment guide.
    Custom(CustomAlignment),
}

impl VerticalAlignment {
    /// Create a custom alignment guide backed by an [`AlignmentID`].
    #[inline]
    pub fn custom<T: AlignmentID>() -> Self {
        Self::Custom(CustomAlignment::new::<T>())
    }

    /// Get the guide value for this alignment given view dimensions.
    ///
    /// Returns the y-coordinate offset from the view's origin where
    /// the alignment guide is located.
    ///
    /// Note: For text baseline alignments, this falls back to edges.
    /// Use `guide_value_with_baseline` for proper text baseline support.
    #[inline]
    pub fn guide_value(&self, dims: &ViewDimensions) -> f32 {
        match self {
            Self::Top => 0.0,
            Self::Center => dims.height / 2.0,
            Self::Bottom => dims.height,
            // Text baselines need text metrics - fall back to edges
            Self::FirstTextBaseline => 0.0,
            Self::LastTextBaseline => dims.height,
            Self::Custom(custom) => custom.guide_value(dims),
        }
    }

    /// Get the guide value with optional text baseline metrics.
    ///
    /// For text-containing views, pass the baseline offsets from the top
    /// of the view. For non-text views, pass `None` to fall back to edges.
    ///
    /// # Arguments
    /// * `dims` - The view dimensions
    /// * `first_baseline` - Y offset of first text baseline from top (if text)
    /// * `last_baseline` - Y offset of last text baseline from top (if text)
    #[inline]
    pub fn guide_value_with_baseline(
        &self,
        dims: &ViewDimensions,
        first_baseline: Option<f32>,
        last_baseline: Option<f32>,
    ) -> f32 {
        match self {
            Self::Top => 0.0,
            Self::Center => dims.height / 2.0,
            Self::Bottom => dims.height,
            Self::FirstTextBaseline => first_baseline.unwrap_or(0.0),
            Self::LastTextBaseline => last_baseline.unwrap_or(dims.height),
            Self::Custom(custom) => custom.guide_value(dims),
        }
    }

    /// Returns true if this alignment uses text baselines.
    #[inline]
    pub fn is_text_baseline(&self) -> bool {
        matches!(self, Self::FirstTextBaseline | Self::LastTextBaseline)
    }
}

/// Combined horizontal and vertical alignment.
///
/// Used for positioning views within containers like ZStack, Frame,
/// Background, and Overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Alignment {
    pub horizontal: HorizontalAlignment,
    pub vertical: VerticalAlignment,
}

impl Alignment {
    // Basic alignments
    /// Center alignment (horizontal center, vertical center).
    pub const CENTER: Self = Self {
        horizontal: HorizontalAlignment::Center,
        vertical: VerticalAlignment::Center,
    };
    /// Leading alignment (leading edge, vertical center).
    pub const LEADING: Self = Self {
        horizontal: HorizontalAlignment::Leading,
        vertical: VerticalAlignment::Center,
    };
    /// Trailing alignment (trailing edge, vertical center).
    pub const TRAILING: Self = Self {
        horizontal: HorizontalAlignment::Trailing,
        vertical: VerticalAlignment::Center,
    };
    /// Top alignment (horizontal center, top edge).
    pub const TOP: Self = Self {
        horizontal: HorizontalAlignment::Center,
        vertical: VerticalAlignment::Top,
    };
    /// Bottom alignment (horizontal center, bottom edge).
    pub const BOTTOM: Self = Self {
        horizontal: HorizontalAlignment::Center,
        vertical: VerticalAlignment::Bottom,
    };

    // Corner alignments
    /// Top-leading corner alignment.
    pub const TOP_LEADING: Self = Self {
        horizontal: HorizontalAlignment::Leading,
        vertical: VerticalAlignment::Top,
    };
    /// Top-trailing corner alignment.
    pub const TOP_TRAILING: Self = Self {
        horizontal: HorizontalAlignment::Trailing,
        vertical: VerticalAlignment::Top,
    };
    /// Bottom-leading corner alignment.
    pub const BOTTOM_LEADING: Self = Self {
        horizontal: HorizontalAlignment::Leading,
        vertical: VerticalAlignment::Bottom,
    };
    /// Bottom-trailing corner alignment.
    pub const BOTTOM_TRAILING: Self = Self {
        horizontal: HorizontalAlignment::Trailing,
        vertical: VerticalAlignment::Bottom,
    };

    // Text baseline alignments
    /// Leading edge with first text baseline.
    pub const LEADING_FIRST_TEXT_BASELINE: Self = Self {
        horizontal: HorizontalAlignment::Leading,
        vertical: VerticalAlignment::FirstTextBaseline,
    };
    /// Trailing edge with first text baseline.
    pub const TRAILING_FIRST_TEXT_BASELINE: Self = Self {
        horizontal: HorizontalAlignment::Trailing,
        vertical: VerticalAlignment::FirstTextBaseline,
    };
    /// Leading edge with last text baseline.
    pub const LEADING_LAST_TEXT_BASELINE: Self = Self {
        horizontal: HorizontalAlignment::Leading,
        vertical: VerticalAlignment::LastTextBaseline,
    };
    /// Trailing edge with last text baseline.
    pub const TRAILING_LAST_TEXT_BASELINE: Self = Self {
        horizontal: HorizontalAlignment::Trailing,
        vertical: VerticalAlignment::LastTextBaseline,
    };

    /// Create alignment from horizontal and vertical components.
    #[inline]
    pub const fn new(horizontal: HorizontalAlignment, vertical: VerticalAlignment) -> Self {
        Self {
            horizontal,
            vertical,
        }
    }

    /// Compute aligned position for a child within parent bounds.
    ///
    /// Returns a Rect positioned within `parent_bounds` such that
    /// the child's alignment guide matches the parent's alignment guide.
    pub fn align_rect(&self, child_size: Size, parent_bounds: Rect) -> Rect {
        let parent_dims = ViewDimensions::from_size(parent_bounds.size);
        let child_dims = ViewDimensions::from_size(child_size);

        // Get guide values for both parent and child
        let parent_h = self.horizontal.guide_value(&parent_dims);
        let parent_v = self.vertical.guide_value(&parent_dims);
        let child_h = self.horizontal.guide_value(&child_dims);
        let child_v = self.vertical.guide_value(&child_dims);

        // Position child so its guide aligns with parent's guide
        let x = parent_bounds.origin.x + parent_h - child_h;
        let y = parent_bounds.origin.y + parent_v - child_v;

        Rect::from_xywh(x, y, child_size.width, child_size.height)
    }
}

/// Convert from Align2 to Alignment for backwards compatibility.
impl From<Align2> for Alignment {
    fn from(align: Align2) -> Self {
        // Map Align2 constants to Alignment equivalents
        match align {
            Align2::LEFT_TOP => Self::TOP_LEADING,
            Align2::CENTER_TOP => Self::TOP,
            Align2::RIGHT_TOP => Self::TOP_TRAILING,
            Align2::LEFT_CENTER => Self::LEADING,
            Align2::CENTER_CENTER => Self::CENTER,
            Align2::RIGHT_CENTER => Self::TRAILING,
            Align2::LEFT_BOTTOM => Self::BOTTOM_LEADING,
            Align2::CENTER_BOTTOM => Self::BOTTOM,
            Align2::RIGHT_BOTTOM => Self::BOTTOM_TRAILING,
        }
    }
}

/// Convert from HorizontalAlignment to Alignment (uses center vertical).
impl From<HorizontalAlignment> for Alignment {
    fn from(h: HorizontalAlignment) -> Self {
        Self::new(h, VerticalAlignment::Center)
    }
}

/// Convert from VerticalAlignment to Alignment (uses center horizontal).
impl From<VerticalAlignment> for Alignment {
    fn from(v: VerticalAlignment) -> Self {
        Self::new(HorizontalAlignment::Center, v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OneQuarter;

    impl AlignmentID for OneQuarter {
        fn default_value(context: &ViewDimensions) -> f32 {
            context.width / 4.0
        }
    }

    struct OneThird;

    impl AlignmentID for OneThird {
        fn default_value(context: &ViewDimensions) -> f32 {
            context.height / 3.0
        }
    }

    #[test]
    fn test_view_dimensions_new() {
        let dims = ViewDimensions::new(100.0, 50.0);
        assert_eq!(dims.width, 100.0);
        assert_eq!(dims.height, 50.0);
    }

    #[test]
    fn test_view_dimensions_from_size() {
        let size = Size::new(200.0, 100.0);
        let dims = ViewDimensions::from_size(size);
        assert_eq!(dims.width, 200.0);
        assert_eq!(dims.height, 100.0);
    }

    #[test]
    fn test_horizontal_alignment_guide_values() {
        let dims = ViewDimensions::new(100.0, 50.0);

        assert_eq!(HorizontalAlignment::Leading.guide_value(&dims), 0.0);
        assert_eq!(HorizontalAlignment::Center.guide_value(&dims), 50.0);
        assert_eq!(HorizontalAlignment::Trailing.guide_value(&dims), 100.0);
    }

    #[test]
    fn test_custom_horizontal_alignment_guide_values() {
        let dims = ViewDimensions::new(120.0, 50.0);
        let alignment = HorizontalAlignment::custom::<OneQuarter>();

        assert_eq!(alignment.guide_value(&dims), 30.0);
    }

    #[test]
    fn test_custom_horizontal_alignment_rtl() {
        let dims = ViewDimensions::new(120.0, 50.0);
        let alignment = HorizontalAlignment::custom::<OneQuarter>();

        assert_eq!(
            alignment.guide_value_rtl(&dims, LayoutDirection::LeftToRight),
            30.0
        );
        assert_eq!(
            alignment.guide_value_rtl(&dims, LayoutDirection::RightToLeft),
            90.0
        );
    }

    #[test]
    fn test_vertical_alignment_guide_values() {
        let dims = ViewDimensions::new(100.0, 80.0);

        assert_eq!(VerticalAlignment::Top.guide_value(&dims), 0.0);
        assert_eq!(VerticalAlignment::Center.guide_value(&dims), 40.0);
        assert_eq!(VerticalAlignment::Bottom.guide_value(&dims), 80.0);
        // Text baselines fall back to edges for now
        assert_eq!(VerticalAlignment::FirstTextBaseline.guide_value(&dims), 0.0);
        assert_eq!(VerticalAlignment::LastTextBaseline.guide_value(&dims), 80.0);
    }

    #[test]
    fn test_custom_vertical_alignment_guide_values() {
        let dims = ViewDimensions::new(100.0, 90.0);
        let alignment = VerticalAlignment::custom::<OneThird>();

        assert_eq!(alignment.guide_value(&dims), 30.0);
    }

    #[test]
    fn test_alignment_constants() {
        assert_eq!(Alignment::CENTER.horizontal, HorizontalAlignment::Center);
        assert_eq!(Alignment::CENTER.vertical, VerticalAlignment::Center);

        assert_eq!(
            Alignment::TOP_LEADING.horizontal,
            HorizontalAlignment::Leading
        );
        assert_eq!(Alignment::TOP_LEADING.vertical, VerticalAlignment::Top);

        assert_eq!(
            Alignment::BOTTOM_TRAILING.horizontal,
            HorizontalAlignment::Trailing
        );
        assert_eq!(
            Alignment::BOTTOM_TRAILING.vertical,
            VerticalAlignment::Bottom
        );
    }

    #[test]
    fn test_alignment_align_rect_center() {
        let parent = Rect::from_xywh(0.0, 0.0, 200.0, 100.0);
        let child_size = Size::new(50.0, 30.0);

        let result = Alignment::CENTER.align_rect(child_size, parent);

        // Child should be centered: (200-50)/2 = 75, (100-30)/2 = 35
        assert_eq!(result.origin.x, 75.0);
        assert_eq!(result.origin.y, 35.0);
        assert_eq!(result.size.width, 50.0);
        assert_eq!(result.size.height, 30.0);
    }

    #[test]
    fn test_alignment_align_rect_top_leading() {
        let parent = Rect::from_xywh(10.0, 20.0, 200.0, 100.0);
        let child_size = Size::new(50.0, 30.0);

        let result = Alignment::TOP_LEADING.align_rect(child_size, parent);

        // Child should be at top-left corner of parent
        assert_eq!(result.origin.x, 10.0);
        assert_eq!(result.origin.y, 20.0);
    }

    #[test]
    fn test_alignment_align_rect_bottom_trailing() {
        let parent = Rect::from_xywh(0.0, 0.0, 200.0, 100.0);
        let child_size = Size::new(50.0, 30.0);

        let result = Alignment::BOTTOM_TRAILING.align_rect(child_size, parent);

        // Child should be at bottom-right corner: 200-50=150, 100-30=70
        assert_eq!(result.origin.x, 150.0);
        assert_eq!(result.origin.y, 70.0);
    }

    #[test]
    fn test_alignment_align_rect_leading() {
        let parent = Rect::from_xywh(0.0, 0.0, 200.0, 100.0);
        let child_size = Size::new(50.0, 30.0);

        let result = Alignment::LEADING.align_rect(child_size, parent);

        // Leading = left edge, vertically centered
        assert_eq!(result.origin.x, 0.0);
        assert_eq!(result.origin.y, 35.0); // (100-30)/2
    }

    #[test]
    fn test_alignment_from_align2() {
        let align = Alignment::from(Align2::LEFT_TOP);
        assert_eq!(align, Alignment::TOP_LEADING);

        let align = Alignment::from(Align2::CENTER_CENTER);
        assert_eq!(align, Alignment::CENTER);

        let align = Alignment::from(Align2::RIGHT_BOTTOM);
        assert_eq!(align, Alignment::BOTTOM_TRAILING);
    }

    #[test]
    fn test_alignment_from_horizontal() {
        let align = Alignment::from(HorizontalAlignment::Leading);
        assert_eq!(align, Alignment::LEADING);

        let align = Alignment::from(HorizontalAlignment::Trailing);
        assert_eq!(align, Alignment::TRAILING);
    }

    #[test]
    fn test_alignment_from_vertical() {
        let align = Alignment::from(VerticalAlignment::Top);
        assert_eq!(align, Alignment::TOP);

        let align = Alignment::from(VerticalAlignment::Bottom);
        assert_eq!(align, Alignment::BOTTOM);
    }

    #[test]
    fn test_alignment_default() {
        let align = Alignment::default();
        assert_eq!(align, Alignment::CENTER);
    }

    #[test]
    fn test_horizontal_alignment_default() {
        let h = HorizontalAlignment::default();
        assert_eq!(h, HorizontalAlignment::Center);
    }

    #[test]
    fn test_vertical_alignment_default() {
        let v = VerticalAlignment::default();
        assert_eq!(v, VerticalAlignment::Center);
    }

    // New tests for GuideValue, LayoutDirection, and advanced features

    #[test]
    fn test_guide_value_default() {
        let gv = GuideValue::default();
        assert_eq!(gv, GuideValue::Default);
    }

    #[test]
    fn test_guide_value_resolve_default() {
        let gv = GuideValue::Default;
        assert_eq!(gv.resolve(50.0, 100.0), 50.0);
    }

    #[test]
    fn test_guide_value_resolve_absolute() {
        let gv = GuideValue::Absolute(25.0);
        assert_eq!(gv.resolve(50.0, 100.0), 25.0);
    }

    #[test]
    fn test_guide_value_resolve_fraction() {
        let gv = GuideValue::Fraction(0.25);
        assert_eq!(gv.resolve(50.0, 100.0), 25.0); // 0.25 * 100

        let gv = GuideValue::Fraction(0.5);
        assert_eq!(gv.resolve(0.0, 200.0), 100.0); // 0.5 * 200
    }

    #[test]
    fn test_guide_value_resolve_offset() {
        let gv = GuideValue::Offset(10.0);
        assert_eq!(gv.resolve(50.0, 100.0), 60.0); // 50 + 10

        let gv = GuideValue::Offset(-20.0);
        assert_eq!(gv.resolve(50.0, 100.0), 30.0); // 50 - 20
    }

    #[test]
    fn test_guide_value_from_f32() {
        let gv: GuideValue = 42.0.into();
        assert_eq!(gv, GuideValue::Absolute(42.0));
    }

    #[test]
    fn test_layout_direction_default() {
        let dir = LayoutDirection::default();
        assert_eq!(dir, LayoutDirection::LeftToRight);
    }

    #[test]
    fn test_horizontal_alignment_rtl_leading() {
        let dims = ViewDimensions::new(100.0, 50.0);

        // LTR: Leading = left (0.0)
        assert_eq!(
            HorizontalAlignment::Leading.guide_value_rtl(&dims, LayoutDirection::LeftToRight),
            0.0
        );

        // RTL: Leading = right (100.0)
        assert_eq!(
            HorizontalAlignment::Leading.guide_value_rtl(&dims, LayoutDirection::RightToLeft),
            100.0
        );
    }

    #[test]
    fn test_horizontal_alignment_rtl_trailing() {
        let dims = ViewDimensions::new(100.0, 50.0);

        // LTR: Trailing = right (100.0)
        assert_eq!(
            HorizontalAlignment::Trailing.guide_value_rtl(&dims, LayoutDirection::LeftToRight),
            100.0
        );

        // RTL: Trailing = left (0.0)
        assert_eq!(
            HorizontalAlignment::Trailing.guide_value_rtl(&dims, LayoutDirection::RightToLeft),
            0.0
        );
    }

    #[test]
    fn test_horizontal_alignment_rtl_center() {
        let dims = ViewDimensions::new(100.0, 50.0);

        // Center is unaffected by RTL
        assert_eq!(
            HorizontalAlignment::Center.guide_value_rtl(&dims, LayoutDirection::LeftToRight),
            50.0
        );
        assert_eq!(
            HorizontalAlignment::Center.guide_value_rtl(&dims, LayoutDirection::RightToLeft),
            50.0
        );
    }

    #[test]
    fn test_vertical_alignment_with_baseline() {
        let dims = ViewDimensions::new(100.0, 80.0);

        // Non-baseline alignments ignore baseline params
        assert_eq!(
            VerticalAlignment::Top.guide_value_with_baseline(&dims, Some(20.0), Some(60.0)),
            0.0
        );
        assert_eq!(
            VerticalAlignment::Center.guide_value_with_baseline(&dims, Some(20.0), Some(60.0)),
            40.0
        );
        assert_eq!(
            VerticalAlignment::Bottom.guide_value_with_baseline(&dims, Some(20.0), Some(60.0)),
            80.0
        );

        // Baseline alignments use provided metrics
        assert_eq!(
            VerticalAlignment::FirstTextBaseline.guide_value_with_baseline(
                &dims,
                Some(20.0),
                Some(60.0)
            ),
            20.0
        );
        assert_eq!(
            VerticalAlignment::LastTextBaseline.guide_value_with_baseline(
                &dims,
                Some(20.0),
                Some(60.0)
            ),
            60.0
        );
    }

    #[test]
    fn test_vertical_alignment_with_baseline_fallback() {
        let dims = ViewDimensions::new(100.0, 80.0);

        // Without baseline metrics, fall back to edges
        assert_eq!(
            VerticalAlignment::FirstTextBaseline.guide_value_with_baseline(&dims, None, None),
            0.0
        );
        assert_eq!(
            VerticalAlignment::LastTextBaseline.guide_value_with_baseline(&dims, None, None),
            80.0
        );
    }

    #[test]
    fn test_vertical_alignment_is_text_baseline() {
        assert!(!VerticalAlignment::Top.is_text_baseline());
        assert!(!VerticalAlignment::Center.is_text_baseline());
        assert!(!VerticalAlignment::Bottom.is_text_baseline());
        assert!(VerticalAlignment::FirstTextBaseline.is_text_baseline());
        assert!(VerticalAlignment::LastTextBaseline.is_text_baseline());
    }

    #[test]
    fn test_view_dimensions_horizontal_guide() {
        let dims = ViewDimensions::new(100.0, 50.0);

        assert_eq!(dims.horizontal_guide(HorizontalAlignment::Leading), 0.0);
        assert_eq!(dims.horizontal_guide(HorizontalAlignment::Center), 50.0);
        assert_eq!(dims.horizontal_guide(HorizontalAlignment::Trailing), 100.0);
    }

    #[test]
    fn test_view_dimensions_vertical_guide() {
        let dims = ViewDimensions::new(100.0, 80.0);

        assert_eq!(dims.vertical_guide(VerticalAlignment::Top), 0.0);
        assert_eq!(dims.vertical_guide(VerticalAlignment::Center), 40.0);
        assert_eq!(dims.vertical_guide(VerticalAlignment::Bottom), 80.0);
    }

    #[test]
    fn test_view_dimensions_horizontal_guide_rtl() {
        let dims = ViewDimensions::new(100.0, 50.0);

        assert_eq!(
            dims.horizontal_guide_rtl(HorizontalAlignment::Leading, LayoutDirection::LeftToRight),
            0.0
        );
        assert_eq!(
            dims.horizontal_guide_rtl(HorizontalAlignment::Leading, LayoutDirection::RightToLeft),
            100.0
        );
    }
}
