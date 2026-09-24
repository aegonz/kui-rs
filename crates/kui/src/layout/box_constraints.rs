//! Flutter-style box constraints: a `[min, max]` size range per axis.
//!
//! Layout-engine-v2 constraint vocabulary; the value passed down
//! `Element::layout`. See
//! `docs/superpowers/specs/2026-05-29-kui-layout-engine-v2-design.md` §5.

use crate::layout::{EdgeInsets, Size};

/// Epsilon for constraint equality — matches [`SizeConstraint`]'s tolerance so
/// the owner's `last_constraints == constraints` cache check does not churn on
/// sub-pixel float noise.
const LAYOUT_EPSILON: f32 = 0.001;

/// Flutter-style box constraints: an inclusive `[min, max]` size range per axis.
///
/// `max.width` / `max.height` may be [`f32::INFINITY`], meaning "unbounded on
/// that axis". A child's returned size must satisfy `constrain(size) == size`
/// (asserted by the layout owner in debug builds).
#[derive(Debug, Clone, Copy)]
pub struct BoxConstraints {
    /// Minimum size the parent will accept, per axis.
    pub min: Size,
    /// Maximum size the parent will accept, per axis. `f32::INFINITY` on an
    /// axis means unbounded.
    pub max: Size,
}

impl BoxConstraints {
    /// Construct from an explicit `[min, max]` range.
    #[inline]
    pub const fn new(min: Size, max: Size) -> Self {
        Self { min, max }
    }

    /// Tight constraints: `min == max == size`. The child has no choice of size.
    #[inline]
    pub const fn tight(size: Size) -> Self {
        Self {
            min: size,
            max: size,
        }
    }

    /// Loose constraints: `min == 0`, `max == size`. The child may take any
    /// size from zero up to `size`.
    #[inline]
    pub const fn loose(size: Size) -> Self {
        Self {
            min: Size::ZERO,
            max: size,
        }
    }

    /// Fully unbounded: `min == 0`, `max == ∞` on both axes.
    #[inline]
    pub const fn unbounded() -> Self {
        Self {
            min: Size::ZERO,
            max: Size::new(f32::INFINITY, f32::INFINITY),
        }
    }

    /// True when both axes are tight (`min == max`). This is the primitive
    /// behind relayout-boundary derivation (§6).
    #[inline]
    pub fn is_tight(&self) -> bool {
        self.has_tight_width() && self.has_tight_height()
    }

    /// True when the width axis is tight.
    #[inline]
    pub fn has_tight_width(&self) -> bool {
        (self.max.width - self.min.width).abs() < LAYOUT_EPSILON
    }

    /// True when the height axis is tight.
    #[inline]
    pub fn has_tight_height(&self) -> bool {
        (self.max.height - self.min.height).abs() < LAYOUT_EPSILON
    }

    /// True when the width axis has a finite maximum.
    #[inline]
    pub fn has_bounded_width(&self) -> bool {
        self.max.width.is_finite()
    }

    /// True when the height axis has a finite maximum.
    #[inline]
    pub fn has_bounded_height(&self) -> bool {
        self.max.height.is_finite()
    }

    /// Clamp a width into `[min.width, max.width]`.
    #[inline]
    pub fn constrain_width(&self, width: f32) -> f32 {
        width.clamp(self.min.width, self.max.width)
    }

    /// Clamp a height into `[min.height, max.height]`.
    #[inline]
    pub fn constrain_height(&self, height: f32) -> f32 {
        height.clamp(self.min.height, self.max.height)
    }

    /// Clamp a size into the constraint box on both axes. The invariant every
    /// `layout` result must satisfy: `c.constrain(returned) == returned`.
    #[inline]
    pub fn constrain(&self, size: Size) -> Size {
        Size::new(
            self.constrain_width(size.width),
            self.constrain_height(size.height),
        )
    }

    /// Return constraints as close to `self` as possible while lying entirely
    /// within `other`. Mirrors Flutter's `BoxConstraints::enforce` — used when
    /// a child wants to further restrict the box its parent handed it.
    #[inline]
    pub fn enforce(&self, other: BoxConstraints) -> Self {
        Self {
            min: Size::new(
                self.min.width.clamp(other.min.width, other.max.width),
                self.min.height.clamp(other.min.height, other.max.height),
            ),
            max: Size::new(
                self.max.width.clamp(other.min.width, other.max.width),
                self.max.height.clamp(other.min.height, other.max.height),
            ),
        }
    }

    /// Shrink the constraint box by `insets` on each axis (for padding-like
    /// wrappers). Both `min` and `max` are reduced by the total horizontal /
    /// vertical inset, floored at zero, with `min` clamped not to exceed `max`.
    #[inline]
    pub fn deflate(&self, insets: EdgeInsets) -> Self {
        let horizontal = insets.horizontal();
        let vertical = insets.vertical();
        let max = Size::new(
            (self.max.width - horizontal).max(0.0),
            (self.max.height - vertical).max(0.0),
        );
        let min = Size::new(
            (self.min.width - horizontal).max(0.0).min(max.width),
            (self.min.height - vertical).max(0.0).min(max.height),
        );
        Self { min, max }
    }
}

impl PartialEq for BoxConstraints {
    fn eq(&self, other: &Self) -> bool {
        approx_eq(self.min.width, other.min.width)
            && approx_eq(self.min.height, other.min.height)
            && approx_eq(self.max.width, other.max.width)
            && approx_eq(self.max.height, other.max.height)
    }
}

/// Epsilon float compare that treats infinities exactly (a naive
/// `(a - b).abs() < eps` yields `NaN < eps == false` for `∞ - ∞`, which would
/// make unbounded constraints unequal to themselves and churn the cache).
#[inline]
fn approx_eq(a: f32, b: f32) -> bool {
    if a.is_infinite() || b.is_infinite() {
        a == b
    } else {
        (a - b).abs() < LAYOUT_EPSILON
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Size;

    #[test]
    fn tight_constraints_are_tight_and_pin_size() {
        let c = BoxConstraints::tight(Size::new(100.0, 40.0));
        assert!(c.is_tight());
        assert!(c.has_tight_width());
        assert!(c.has_tight_height());
        // a tight box forces its size regardless of desired
        assert_eq!(c.constrain(Size::new(999.0, 1.0)), Size::new(100.0, 40.0));
    }

    #[test]
    fn loose_constraints_have_zero_min() {
        let c = BoxConstraints::loose(Size::new(100.0, 40.0));
        assert!(!c.is_tight());
        assert_eq!(c.min, Size::ZERO);
        assert_eq!(c.max, Size::new(100.0, 40.0));
        // smaller desired passes through; larger clamps to max
        assert_eq!(c.constrain(Size::new(30.0, 10.0)), Size::new(30.0, 10.0));
        assert_eq!(c.constrain(Size::new(150.0, 80.0)), Size::new(100.0, 40.0));
    }

    #[test]
    fn unbounded_is_infinite_max() {
        let c = BoxConstraints::unbounded();
        assert!(!c.has_bounded_width());
        assert!(!c.has_bounded_height());
        assert_eq!(c.min, Size::ZERO);
    }

    #[test]
    fn constrain_raises_below_min() {
        let c = BoxConstraints::new(Size::new(50.0, 20.0), Size::new(100.0, 40.0));
        // below min -> raised to min
        assert_eq!(c.constrain(Size::new(10.0, 5.0)), Size::new(50.0, 20.0));
        // within range -> unchanged
        assert_eq!(c.constrain(Size::new(70.0, 30.0)), Size::new(70.0, 30.0));
    }

    #[test]
    fn enforce_clamps_into_outer_range() {
        let inner = BoxConstraints::new(Size::new(10.0, 10.0), Size::new(200.0, 200.0));
        let outer = BoxConstraints::new(Size::new(50.0, 50.0), Size::new(100.0, 100.0));
        let r = inner.enforce(outer);
        assert_eq!(r.min, Size::new(50.0, 50.0)); // raised into outer
        assert_eq!(r.max, Size::new(100.0, 100.0)); // lowered into outer
    }

    #[test]
    fn partial_eq_uses_epsilon() {
        let a = BoxConstraints::tight(Size::new(100.0, 40.0));
        let b = BoxConstraints::tight(Size::new(100.0 + 0.0001, 40.0));
        assert_eq!(a, b);
        let c = BoxConstraints::tight(Size::new(100.5, 40.0));
        assert_ne!(a, c);
    }

    #[test]
    fn partial_eq_handles_unbounded() {
        // INF must compare equal to itself (naive epsilon would yield NaN<eps == false)
        assert_eq!(BoxConstraints::unbounded(), BoxConstraints::unbounded());
        assert_ne!(
            BoxConstraints::unbounded(),
            BoxConstraints::loose(Size::new(100.0, 100.0))
        );
    }
}
