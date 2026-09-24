//! Layout constraints for the component system.
//!
//! This module provides [`SizeConstraint`] (the per-axis constraint
//! primitive) and [`Flexibility`]. The layout pass speaks
//! `crate::layout::BoxConstraints`; `SizeConstraint` is the per-axis
//! vocabulary containers reason in.
//!
//! # Example
//!
//! ```
//! use kui::layout::SizeConstraint;
//!
//! let c = SizeConstraint::AtMost(300.0);
//! assert_eq!(c.max_value(), Some(300.0));
//! assert_eq!(c.resolve(500.0), 300.0); // clamp desired down to the ceiling
//! ```

use super::Size;

/// Epsilon for layout cache comparisons.
///
/// This value represents sub-pixel precision. If you experience cache churn
/// (too many misses) or stale layouts (values not updating), adjust this constant.
/// Smaller values = more accurate but more cache misses.
/// Larger values = fewer cache misses but risk stale layouts.
const LAYOUT_EPSILON: f32 = 0.001;

/// A size constraint for a single axis.
///
/// Used in layout to communicate how much space is available or required.
///
/// Note: `PartialEq` uses epsilon comparison (0.001) for float values to avoid
/// cache churn from tiny floating point differences in layout calculations.
#[derive(Debug, Clone, Copy, Default)]
pub enum SizeConstraint {
    /// Must be exactly this size.
    Exact(f32),
    /// Can be up to this size (but not more).
    AtMost(f32),
    /// No constraint - use as much space as needed.
    #[default]
    Unconstrained,
}

impl SizeConstraint {
    /// Create an exact constraint.
    #[inline]
    pub const fn exact(value: f32) -> Self {
        Self::Exact(value)
    }

    /// Create an at-most constraint.
    #[inline]
    pub const fn at_most(value: f32) -> Self {
        Self::AtMost(value)
    }

    /// Create an unconstrained constraint.
    #[inline]
    pub const fn unconstrained() -> Self {
        Self::Unconstrained
    }

    /// Check if this is an exact constraint.
    #[inline]
    pub const fn is_exact(&self) -> bool {
        matches!(self, Self::Exact(_))
    }

    /// Check if this is unconstrained.
    #[inline]
    pub const fn is_unconstrained(&self) -> bool {
        matches!(self, Self::Unconstrained)
    }

    /// Get the maximum value allowed by this constraint.
    ///
    /// Returns `None` for unconstrained.
    #[inline]
    pub const fn max_value(&self) -> Option<f32> {
        match self {
            Self::Exact(v) | Self::AtMost(v) => Some(*v),
            Self::Unconstrained => None,
        }
    }

    /// Get the exact value if this is an exact constraint.
    #[inline]
    pub const fn exact_value(&self) -> Option<f32> {
        match self {
            Self::Exact(v) => Some(*v),
            _ => None,
        }
    }

    /// Resolve this constraint to a concrete value.
    ///
    /// - `Exact(v)` returns `v`
    /// - `AtMost(v)` returns `min(desired, v)`
    /// - `Unconstrained` returns `desired`
    #[inline]
    pub fn resolve(&self, desired: f32) -> f32 {
        match self {
            Self::Exact(v) => *v,
            Self::AtMost(v) => desired.min(*v),
            Self::Unconstrained => desired,
        }
    }

    /// Resolve a constraint for intrinsically-sized primitives — `Exact` is
    /// treated as a ceiling rather than a hard contract, so the primitive
    /// reports its intrinsic size when smaller than the proposal and
    /// clamps down only when intrinsic exceeds it. This is the contract
    /// used by `Button`, `TextField`, `SymbolView`, `Image`, `GraphicView`,
    /// etc., matching how Web/SwiftUI/Flutter buttons size themselves and
    /// let the parent align them within its slot.
    #[inline]
    pub fn clamp_intrinsic(&self, desired: f32) -> f32 {
        match self {
            Self::Exact(v) | Self::AtMost(v) => desired.min(*v),
            Self::Unconstrained => desired,
        }
    }

    /// Shrink the constraint by an amount (e.g., for padding).
    ///
    /// Returns a new constraint reduced by `amount`.
    #[inline]
    pub fn shrink(&self, amount: f32) -> Self {
        match self {
            Self::Exact(v) => Self::Exact((v - amount).max(0.0)),
            Self::AtMost(v) => Self::AtMost((v - amount).max(0.0)),
            Self::Unconstrained => Self::Unconstrained,
        }
    }

    /// Convert to a finite value, using `default` for unconstrained.
    #[inline]
    pub fn to_finite(&self, default: f32) -> f32 {
        match self {
            Self::Exact(v) | Self::AtMost(v) => *v,
            Self::Unconstrained => default,
        }
    }
}

impl From<f32> for SizeConstraint {
    #[inline]
    fn from(value: f32) -> Self {
        Self::Exact(value)
    }
}

impl PartialEq for SizeConstraint {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (SizeConstraint::Exact(a), SizeConstraint::Exact(b)) => (a - b).abs() < LAYOUT_EPSILON,
            (SizeConstraint::AtMost(a), SizeConstraint::AtMost(b)) => {
                (a - b).abs() < LAYOUT_EPSILON
            }
            (SizeConstraint::Unconstrained, SizeConstraint::Unconstrained) => true,
            _ => false,
        }
    }
}

impl Eq for SizeConstraint {}

/// Flexibility of a component in layout.
///
/// Determines how a component behaves when there's extra space
/// or when space needs to be distributed among siblings.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Flexibility {
    /// Cannot grow or shrink - uses exactly its natural size.
    #[default]
    Fixed,
    /// Can grow or shrink with a priority (higher = more flexible).
    Flexible {
        /// Priority for space distribution (0-255).
        /// Higher priority components get space first.
        priority: u8,
    },
    /// Expands to fill all remaining space (like Spacer).
    Expandable,
    /// Can shrink when overflow occurs, with a minimum size.
    ///
    /// When the total size of children exceeds available space,
    /// shrinkable elements are compressed proportionally,
    /// starting with the largest elements first.
    Shrinkable {
        /// Priority for shrinking (higher = shrinks first, 0-255).
        shrink_priority: u8,
        /// Minimum size this element can shrink to.
        min_size: f32,
    },
    /// Can both grow and shrink as needed.
    ///
    /// Combines the behaviors of Flexible and Shrinkable.
    FlexibleShrinkable {
        /// Priority for growing (0-255).
        grow_priority: u8,
        /// Priority for shrinking (0-255).
        shrink_priority: u8,
        /// Minimum size when shrinking.
        min_size: f32,
    },
}

impl Flexibility {
    /// Create a fixed flexibility.
    #[inline]
    pub const fn fixed() -> Self {
        Self::Fixed
    }

    /// Create a flexible component with default priority.
    #[inline]
    pub const fn flexible() -> Self {
        Self::Flexible { priority: 128 }
    }

    /// Create a flexible component with specific priority.
    #[inline]
    pub const fn flexible_with_priority(priority: u8) -> Self {
        Self::Flexible { priority }
    }

    /// Create an expandable flexibility (fills remaining space).
    #[inline]
    pub const fn expandable() -> Self {
        Self::Expandable
    }

    /// Create a shrinkable flexibility with default priority.
    #[inline]
    pub const fn shrinkable(min_size: f32) -> Self {
        Self::Shrinkable {
            shrink_priority: 128,
            min_size,
        }
    }

    /// Create a shrinkable flexibility with specific priority.
    #[inline]
    pub const fn shrinkable_with_priority(min_size: f32, priority: u8) -> Self {
        Self::Shrinkable {
            shrink_priority: priority,
            min_size,
        }
    }

    /// Create a flexible+shrinkable flexibility.
    #[inline]
    pub const fn flexible_shrinkable(min_size: f32) -> Self {
        Self::FlexibleShrinkable {
            grow_priority: 128,
            shrink_priority: 128,
            min_size,
        }
    }

    /// Check if this is fixed.
    #[inline]
    pub const fn is_fixed(&self) -> bool {
        matches!(self, Self::Fixed)
    }

    /// Check if this is flexible (can grow).
    #[inline]
    pub const fn is_flexible(&self) -> bool {
        matches!(
            self,
            Self::Flexible { .. } | Self::Expandable | Self::FlexibleShrinkable { .. }
        )
    }

    /// Check if this is expandable.
    #[inline]
    pub const fn is_expandable(&self) -> bool {
        matches!(self, Self::Expandable)
    }

    /// Check if this is shrinkable.
    #[inline]
    pub const fn is_shrinkable(&self) -> bool {
        matches!(
            self,
            Self::Shrinkable { .. } | Self::FlexibleShrinkable { .. }
        )
    }

    /// Get the grow priority (0 for Fixed/Shrinkable, 255 for Expandable).
    #[inline]
    pub const fn grow_priority(&self) -> u8 {
        match self {
            Self::Fixed | Self::Shrinkable { .. } => 0,
            Self::Flexible { priority } => *priority,
            Self::FlexibleShrinkable { grow_priority, .. } => *grow_priority,
            Self::Expandable => 255,
        }
    }

    /// Get the shrink priority (0 for Fixed/Flexible/Expandable).
    #[inline]
    pub const fn shrink_priority(&self) -> u8 {
        match self {
            Self::Fixed | Self::Flexible { .. } | Self::Expandable => 0,
            Self::Shrinkable {
                shrink_priority, ..
            }
            | Self::FlexibleShrinkable {
                shrink_priority, ..
            } => *shrink_priority,
        }
    }

    /// Get the minimum size for shrinkable elements (0 for non-shrinkable).
    #[inline]
    pub const fn min_size(&self) -> f32 {
        match self {
            Self::Fixed | Self::Flexible { .. } | Self::Expandable => 0.0,
            Self::Shrinkable { min_size, .. } | Self::FlexibleShrinkable { min_size, .. } => {
                *min_size
            }
        }
    }

    /// Get the priority (legacy method, returns grow_priority).
    #[inline]
    pub const fn priority(&self) -> u8 {
        self.grow_priority()
    }
}

/// Axis for layout operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Axis {
    /// Horizontal axis (width).
    Horizontal,
    /// Vertical axis (height).
    Vertical,
}

impl Axis {
    /// Get the perpendicular axis.
    #[inline]
    pub const fn perpendicular(&self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }

    /// Extract the relevant dimension from a Size.
    #[inline]
    pub const fn extract(&self, size: Size) -> f32 {
        match self {
            Self::Horizontal => size.width,
            Self::Vertical => size.height,
        }
    }

    /// Create a Size with the given value on this axis and zero on the other.
    #[inline]
    pub const fn size(&self, value: f32) -> Size {
        match self {
            Self::Horizontal => Size::new(value, 0.0),
            Self::Vertical => Size::new(0.0, value),
        }
    }

    /// Pack a main and cross value into a Size based on this axis.
    #[inline]
    pub const fn pack(&self, main: f32, cross: f32) -> Size {
        match self {
            Self::Horizontal => Size::new(main, cross),
            Self::Vertical => Size::new(cross, main),
        }
    }

    /// Unpack a Size into (main, cross) based on this axis.
    #[inline]
    pub const fn unpack(&self, size: Size) -> (f32, f32) {
        match self {
            Self::Horizontal => (size.width, size.height),
            Self::Vertical => (size.height, size.width),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod size_constraint_tests {
        use super::*;

        #[test]
        fn test_exact() {
            let c = SizeConstraint::exact(100.0);
            assert!(c.is_exact());
            assert!(!c.is_unconstrained());
            assert_eq!(c.exact_value(), Some(100.0));
            assert_eq!(c.max_value(), Some(100.0));
        }

        #[test]
        fn test_at_most() {
            let c = SizeConstraint::at_most(100.0);
            assert!(!c.is_exact());
            assert!(!c.is_unconstrained());
            assert_eq!(c.exact_value(), None);
            assert_eq!(c.max_value(), Some(100.0));
        }

        #[test]
        fn test_unconstrained() {
            let c = SizeConstraint::unconstrained();
            assert!(!c.is_exact());
            assert!(c.is_unconstrained());
            assert_eq!(c.exact_value(), None);
            assert_eq!(c.max_value(), None);
        }

        #[test]
        fn test_resolve_exact() {
            let c = SizeConstraint::exact(100.0);
            assert_eq!(c.resolve(50.0), 100.0);
            assert_eq!(c.resolve(150.0), 100.0);
        }

        #[test]
        fn test_resolve_at_most() {
            let c = SizeConstraint::at_most(100.0);
            assert_eq!(c.resolve(50.0), 50.0);
            assert_eq!(c.resolve(150.0), 100.0);
        }

        #[test]
        fn test_resolve_unconstrained() {
            let c = SizeConstraint::unconstrained();
            assert_eq!(c.resolve(50.0), 50.0);
            assert_eq!(c.resolve(150.0), 150.0);
        }

        #[test]
        fn test_shrink() {
            assert_eq!(
                SizeConstraint::exact(100.0).shrink(20.0),
                SizeConstraint::exact(80.0)
            );
            assert_eq!(
                SizeConstraint::at_most(100.0).shrink(20.0),
                SizeConstraint::at_most(80.0)
            );
            assert_eq!(
                SizeConstraint::unconstrained().shrink(20.0),
                SizeConstraint::unconstrained()
            );
        }

        #[test]
        fn test_shrink_clamped() {
            assert_eq!(
                SizeConstraint::exact(10.0).shrink(20.0),
                SizeConstraint::exact(0.0)
            );
        }

        #[test]
        fn test_to_finite() {
            assert_eq!(SizeConstraint::exact(100.0).to_finite(50.0), 100.0);
            assert_eq!(SizeConstraint::at_most(100.0).to_finite(50.0), 100.0);
            assert_eq!(SizeConstraint::unconstrained().to_finite(50.0), 50.0);
        }

        #[test]
        fn test_default() {
            assert_eq!(SizeConstraint::default(), SizeConstraint::Unconstrained);
        }

        #[test]
        fn test_from_f32() {
            let c: SizeConstraint = 100.0.into();
            assert_eq!(c, SizeConstraint::Exact(100.0));
        }

        #[test]
        fn test_epsilon_equality_exact() {
            // Values within epsilon should be equal
            let a = SizeConstraint::exact(100.0);
            let b = SizeConstraint::exact(100.0 + 0.0001);
            assert_eq!(a, b);

            // Values outside epsilon should not be equal
            let c = SizeConstraint::exact(100.0 + 0.01);
            assert_ne!(a, c);
        }

        #[test]
        fn test_epsilon_equality_at_most() {
            // Values within epsilon should be equal
            let a = SizeConstraint::at_most(100.0);
            let b = SizeConstraint::at_most(100.0 + 0.0001);
            assert_eq!(a, b);

            // Values outside epsilon should not be equal
            let c = SizeConstraint::at_most(100.0 + 0.01);
            assert_ne!(a, c);
        }

        #[test]
        fn test_equality_different_variants() {
            // Different variants should never be equal
            assert_ne!(SizeConstraint::exact(100.0), SizeConstraint::at_most(100.0));
            assert_ne!(
                SizeConstraint::exact(100.0),
                SizeConstraint::unconstrained()
            );
            assert_ne!(
                SizeConstraint::at_most(100.0),
                SizeConstraint::unconstrained()
            );
        }
    }

    mod flexibility_tests {
        use super::*;

        #[test]
        fn test_fixed() {
            let f = Flexibility::fixed();
            assert!(f.is_fixed());
            assert!(!f.is_flexible());
            assert!(!f.is_expandable());
            assert_eq!(f.priority(), 0);
        }

        #[test]
        fn test_flexible() {
            let f = Flexibility::flexible();
            assert!(!f.is_fixed());
            assert!(f.is_flexible());
            assert!(!f.is_expandable());
            assert_eq!(f.priority(), 128);
        }

        #[test]
        fn test_flexible_with_priority() {
            let f = Flexibility::flexible_with_priority(50);
            assert!(f.is_flexible());
            assert_eq!(f.priority(), 50);
        }

        #[test]
        fn test_expandable() {
            let f = Flexibility::expandable();
            assert!(!f.is_fixed());
            assert!(f.is_flexible());
            assert!(f.is_expandable());
            assert_eq!(f.priority(), 255);
        }

        #[test]
        fn test_shrinkable() {
            let f = Flexibility::shrinkable(50.0);
            assert!(!f.is_fixed());
            assert!(!f.is_flexible()); // Shrinkable alone doesn't grow
            assert!(!f.is_expandable());
            assert!(f.is_shrinkable());
            assert_eq!(f.shrink_priority(), 128);
            assert!((f.min_size() - 50.0).abs() < 0.001);
            assert_eq!(f.grow_priority(), 0);
        }

        #[test]
        fn test_shrinkable_with_priority() {
            let f = Flexibility::shrinkable_with_priority(30.0, 200);
            assert!(f.is_shrinkable());
            assert_eq!(f.shrink_priority(), 200);
            assert!((f.min_size() - 30.0).abs() < 0.001);
        }

        #[test]
        fn test_flexible_shrinkable() {
            let f = Flexibility::flexible_shrinkable(20.0);
            assert!(!f.is_fixed());
            assert!(f.is_flexible());
            assert!(f.is_shrinkable());
            assert_eq!(f.grow_priority(), 128);
            assert_eq!(f.shrink_priority(), 128);
            assert!((f.min_size() - 20.0).abs() < 0.001);
        }

        #[test]
        fn test_default() {
            // Default comparison changed since we removed Eq derive due to f32
            let f = Flexibility::default();
            assert!(f.is_fixed());
        }
    }

    mod axis_tests {
        use super::*;

        #[test]
        fn test_perpendicular() {
            assert_eq!(Axis::Horizontal.perpendicular(), Axis::Vertical);
            assert_eq!(Axis::Vertical.perpendicular(), Axis::Horizontal);
        }

        #[test]
        fn test_extract() {
            let s = Size::new(100.0, 200.0);
            assert_eq!(Axis::Horizontal.extract(s), 100.0);
            assert_eq!(Axis::Vertical.extract(s), 200.0);
        }

        #[test]
        fn test_size() {
            assert_eq!(Axis::Horizontal.size(100.0), Size::new(100.0, 0.0));
            assert_eq!(Axis::Vertical.size(100.0), Size::new(0.0, 100.0));
        }

        #[test]
        fn test_pack() {
            assert_eq!(Axis::Horizontal.pack(100.0, 200.0), Size::new(100.0, 200.0));
            assert_eq!(Axis::Vertical.pack(100.0, 200.0), Size::new(200.0, 100.0));
        }

        #[test]
        fn test_unpack() {
            let s = Size::new(100.0, 200.0);
            assert_eq!(Axis::Horizontal.unpack(s), (100.0, 200.0));
            assert_eq!(Axis::Vertical.unpack(s), (200.0, 100.0));
        }
    }
}
