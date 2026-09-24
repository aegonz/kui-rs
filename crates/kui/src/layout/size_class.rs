//! Size classes for responsive widget layouts.
//!
//! Size classes allow widgets to adapt their layout based on available space.
//! Unlike global environment values, size classes are computed per-widget from
//! their actual bounds, avoiding cross-widget coupling.
//!
//! # Example
//!
//! ```
//! use kui::layout::{SizeClass, Size};
//!
//! // Compute size class from dimensions
//! let (horizontal, vertical) = SizeClass::from_size(Size::new(350.0, 200.0));
//! assert_eq!(horizontal, SizeClass::Regular);
//! assert_eq!(vertical, SizeClass::Regular);
//!
//! // Small widget gets compact class
//! let compact = SizeClass::from_width(150.0);
//! assert_eq!(compact, SizeClass::Compact);
//! ```

use super::Size;

/// Size class for responsive layouts.
///
/// Widgets compute their own size class from layout bounds, allowing them
/// to adapt their presentation based on available space.
///
/// # Thresholds
///
/// - `Compact`: width < 200px - Minimal layout, hide non-essential elements
/// - `Regular`: 200px <= width < 400px - Standard layout
/// - `Expanded`: width >= 400px - Full layout with additional details
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum SizeClass {
    /// Compact layout for small spaces (< 200px).
    /// Use minimal UI, hide non-essential elements.
    Compact,
    /// Regular layout for standard spaces (200-400px).
    #[default]
    Regular,
    /// Expanded layout for large spaces (>= 400px).
    /// Show additional details and controls.
    Expanded,
}

impl SizeClass {
    /// Threshold between Compact and Regular.
    pub const COMPACT_THRESHOLD: f32 = 200.0;
    /// Threshold between Regular and Expanded.
    pub const EXPANDED_THRESHOLD: f32 = 400.0;

    /// Compute size class from width.
    #[inline]
    pub fn from_width(width: f32) -> Self {
        if width < Self::COMPACT_THRESHOLD {
            SizeClass::Compact
        } else if width < Self::EXPANDED_THRESHOLD {
            SizeClass::Regular
        } else {
            SizeClass::Expanded
        }
    }

    /// Compute size class from height.
    #[inline]
    pub fn from_height(height: f32) -> Self {
        Self::from_width(height) // Same thresholds for simplicity
    }

    /// Compute horizontal and vertical size classes from size.
    #[inline]
    pub fn from_size(size: Size) -> (Self, Self) {
        (Self::from_width(size.width), Self::from_height(size.height))
    }

    /// Check if this is the compact size class.
    #[inline]
    pub fn is_compact(self) -> bool {
        matches!(self, SizeClass::Compact)
    }

    /// Check if this is the regular size class.
    #[inline]
    pub fn is_regular(self) -> bool {
        matches!(self, SizeClass::Regular)
    }

    /// Check if this is the expanded size class.
    #[inline]
    pub fn is_expanded(self) -> bool {
        matches!(self, SizeClass::Expanded)
    }

    /// Returns true if this size class is at least as large as `other`.
    #[inline]
    pub fn at_least(self, other: SizeClass) -> bool {
        self.ordinal() >= other.ordinal()
    }

    /// Returns the ordinal value for comparison (Compact=0, Regular=1, Expanded=2).
    #[inline]
    fn ordinal(self) -> u8 {
        match self {
            SizeClass::Compact => 0,
            SizeClass::Regular => 1,
            SizeClass::Expanded => 2,
        }
    }
}

/// Trait for widgets that respond to size class changes.
///
/// Implement this trait to receive notifications when the widget's
/// size class changes due to layout.
pub trait SizeClassAware {
    /// Called when the size class changes.
    ///
    /// # Arguments
    ///
    /// * `horizontal` - The new horizontal size class
    /// * `vertical` - The new vertical size class
    ///
    /// # Returns
    ///
    /// `true` if the widget needs to rebuild its view, `false` otherwise.
    fn on_size_class_changed(&mut self, horizontal: SizeClass, vertical: SizeClass) -> bool;

    /// Get the current horizontal size class.
    fn horizontal_size_class(&self) -> SizeClass;

    /// Get the current vertical size class.
    fn vertical_size_class(&self) -> SizeClass;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_size_class_from_width_compact() {
        assert_eq!(SizeClass::from_width(0.0), SizeClass::Compact);
        assert_eq!(SizeClass::from_width(100.0), SizeClass::Compact);
        assert_eq!(SizeClass::from_width(199.9), SizeClass::Compact);
    }

    #[test]
    fn test_size_class_from_width_regular() {
        assert_eq!(SizeClass::from_width(200.0), SizeClass::Regular);
        assert_eq!(SizeClass::from_width(300.0), SizeClass::Regular);
        assert_eq!(SizeClass::from_width(399.9), SizeClass::Regular);
    }

    #[test]
    fn test_size_class_from_width_expanded() {
        assert_eq!(SizeClass::from_width(400.0), SizeClass::Expanded);
        assert_eq!(SizeClass::from_width(500.0), SizeClass::Expanded);
        assert_eq!(SizeClass::from_width(1000.0), SizeClass::Expanded);
    }

    #[test]
    fn test_size_class_from_size() {
        let (h, v) = SizeClass::from_size(Size::new(350.0, 150.0));
        assert_eq!(h, SizeClass::Regular);
        assert_eq!(v, SizeClass::Compact);
    }

    #[test]
    fn test_size_class_default() {
        assert_eq!(SizeClass::default(), SizeClass::Regular);
    }

    #[test]
    fn test_size_class_is_methods() {
        assert!(SizeClass::Compact.is_compact());
        assert!(!SizeClass::Compact.is_regular());
        assert!(!SizeClass::Compact.is_expanded());

        assert!(!SizeClass::Regular.is_compact());
        assert!(SizeClass::Regular.is_regular());
        assert!(!SizeClass::Regular.is_expanded());

        assert!(!SizeClass::Expanded.is_compact());
        assert!(!SizeClass::Expanded.is_regular());
        assert!(SizeClass::Expanded.is_expanded());
    }

    #[test]
    fn test_size_class_at_least() {
        assert!(SizeClass::Compact.at_least(SizeClass::Compact));
        assert!(!SizeClass::Compact.at_least(SizeClass::Regular));
        assert!(!SizeClass::Compact.at_least(SizeClass::Expanded));

        assert!(SizeClass::Regular.at_least(SizeClass::Compact));
        assert!(SizeClass::Regular.at_least(SizeClass::Regular));
        assert!(!SizeClass::Regular.at_least(SizeClass::Expanded));

        assert!(SizeClass::Expanded.at_least(SizeClass::Compact));
        assert!(SizeClass::Expanded.at_least(SizeClass::Regular));
        assert!(SizeClass::Expanded.at_least(SizeClass::Expanded));
    }

    #[test]
    fn test_size_class_thresholds() {
        assert_eq!(SizeClass::COMPACT_THRESHOLD, 200.0);
        assert_eq!(SizeClass::EXPANDED_THRESHOLD, 400.0);
    }
}
