//! Shadow styling for box shadows and glows.
//!
//! Mirrors CSS `box-shadow` semantics so design tokens that already exist in
//! that vocabulary (drop shadows, accent rings, inset highlights, focus glows)
//! map 1:1 onto the framework. A `Shadow` describes one shadow layer; stack
//! multiple via `Vec<Shadow>` (CSS-order: first entry is front-most).
//!
//! Shadows are static; they do not animate today. If a shadow color depends on
//! component state (focus ring, hover ring), drive that by swapping the whole
//! `Vec<Shadow>` per state in the relevant style struct.

use super::Color;
use crate::layout::EdgeInsets;

/// One shadow layer applied to a rectangular box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    /// Horizontal offset; positive moves right.
    pub offset_x: f32,
    /// Vertical offset; positive moves down.
    pub offset_y: f32,
    /// Gaussian blur radius in CSS pixels (sigma ≈ blur_radius / 2).
    pub blur_radius: f32,
    /// Spread; positive grows the shadow box, negative shrinks it.
    pub spread_radius: f32,
    /// Color (with alpha) of the shadow.
    pub color: Color,
    /// `true` = inset shadow (rendered inside the box).
    pub inset: bool,
}

impl Shadow {
    /// No shadow (transparent, all zeros).
    pub const NONE: Self = Self {
        offset_x: 0.0,
        offset_y: 0.0,
        blur_radius: 0.0,
        spread_radius: 0.0,
        color: Color::TRANSPARENT,
        inset: false,
    };

    /// Create an outset (drop) shadow with no spread.
    #[inline]
    pub const fn new(offset_x: f32, offset_y: f32, blur_radius: f32, color: Color) -> Self {
        Self {
            offset_x,
            offset_y,
            blur_radius,
            spread_radius: 0.0,
            color,
            inset: false,
        }
    }

    /// Alias for [`Shadow::new`].
    #[inline]
    pub const fn drop(offset_x: f32, offset_y: f32, blur_radius: f32, color: Color) -> Self {
        Self::new(offset_x, offset_y, blur_radius, color)
    }

    /// Create an inset shadow.
    #[inline]
    pub const fn inset(offset_x: f32, offset_y: f32, blur_radius: f32, color: Color) -> Self {
        Self {
            offset_x,
            offset_y,
            blur_radius,
            spread_radius: 0.0,
            color,
            inset: true,
        }
    }

    /// Create a hard outset ring (no offset, no blur, only spread).
    ///
    /// Equivalent to CSS `box-shadow: 0 0 0 <spread>px <color>`.
    #[inline]
    pub const fn ring(spread: f32, color: Color) -> Self {
        Self {
            offset_x: 0.0,
            offset_y: 0.0,
            blur_radius: 0.0,
            spread_radius: spread,
            color,
            inset: false,
        }
    }

    /// Set the spread radius.
    #[inline]
    pub const fn with_spread(self, spread: f32) -> Self {
        Self {
            spread_radius: spread,
            ..self
        }
    }

    /// Set the color.
    #[inline]
    pub const fn with_color(self, color: Color) -> Self {
        Self { color, ..self }
    }

    /// Set the offset (replaces both x and y).
    #[inline]
    pub const fn with_offset(self, offset_x: f32, offset_y: f32) -> Self {
        Self {
            offset_x,
            offset_y,
            ..self
        }
    }

    /// Set the blur radius.
    #[inline]
    pub const fn with_blur(self, blur_radius: f32) -> Self {
        Self {
            blur_radius,
            ..self
        }
    }

    /// Convert to / from inset.
    #[inline]
    pub const fn with_inset(self, inset: bool) -> Self {
        Self { inset, ..self }
    }

    /// Returns true if this shadow is effectively invisible.
    #[inline]
    pub fn is_none(&self) -> bool {
        self.color.is_transparent()
            || (self.blur_radius == 0.0
                && self.spread_radius == 0.0
                && self.offset_x == 0.0
                && self.offset_y == 0.0)
    }

    /// Logical-points padding required beyond the box for outset rendering.
    ///
    /// The shadow's bounding box extends `blur + spread` in every direction
    /// past the source box, plus the offset. Inset shadows do not extend
    /// beyond the source box, so they return `EdgeInsets::ZERO`.
    pub fn outset_padding(&self) -> EdgeInsets {
        if self.inset || self.is_none() {
            return EdgeInsets::ZERO;
        }
        let extent = self.blur_radius.max(0.0) + self.spread_radius.max(0.0);
        EdgeInsets {
            top: (extent - self.offset_y).max(0.0),
            right: (extent + self.offset_x).max(0.0),
            bottom: (extent + self.offset_y).max(0.0),
            left: (extent - self.offset_x).max(0.0),
        }
    }

    /// Scale the shadow geometry by a uniform factor.
    ///
    /// Used by `Primitive::transformed` so a shadow rendered at 2× scale
    /// produces a 2× drop shadow rather than the same 8px blur regardless of
    /// the container's scale.
    pub fn scaled(self, scale: f32) -> Self {
        Self {
            offset_x: self.offset_x * scale,
            offset_y: self.offset_y * scale,
            blur_radius: self.blur_radius * scale,
            spread_radius: self.spread_radius * scale,
            color: self.color,
            inset: self.inset,
        }
    }

    /// Multiply the shadow's alpha by `factor` ∈ \[0, 1\].
    pub fn multiply_alpha(self, factor: f32) -> Self {
        Self {
            color: self.color.with_alpha_factor(factor),
            ..self
        }
    }
}

impl Default for Shadow {
    fn default() -> Self {
        Self::NONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_is_invisible() {
        assert!(Shadow::NONE.is_none());
        assert!(Shadow::default().is_none());
    }

    #[test]
    fn new_creates_outset_drop_shadow() {
        let shadow = Shadow::new(2.0, 4.0, 8.0, Color::BLACK);
        assert_eq!(shadow.offset_x, 2.0);
        assert_eq!(shadow.offset_y, 4.0);
        assert_eq!(shadow.blur_radius, 8.0);
        assert_eq!(shadow.spread_radius, 0.0);
        assert_eq!(shadow.color, Color::BLACK);
        assert!(!shadow.inset);
    }

    #[test]
    fn drop_alias_matches_new() {
        let a = Shadow::new(1.0, 2.0, 3.0, Color::RED);
        let b = Shadow::drop(1.0, 2.0, 3.0, Color::RED);
        assert_eq!(a, b);
    }

    #[test]
    fn inset_creates_inset_shadow() {
        let shadow = Shadow::inset(0.0, 1.0, 0.0, Color::WHITE);
        assert!(shadow.inset);
    }

    #[test]
    fn ring_has_only_spread() {
        let shadow = Shadow::ring(6.0, Color::RED);
        assert_eq!(shadow.spread_radius, 6.0);
        assert_eq!(shadow.blur_radius, 0.0);
        assert_eq!(shadow.offset_x, 0.0);
        assert_eq!(shadow.offset_y, 0.0);
        assert!(!shadow.inset);
    }

    #[test]
    fn with_spread_replaces_spread() {
        let s = Shadow::new(0.0, 1.0, 0.0, Color::BLACK).with_spread(-2.0);
        assert_eq!(s.spread_radius, -2.0);
    }

    #[test]
    fn with_color_replaces_color() {
        let s = Shadow::ring(1.0, Color::RED).with_color(Color::BLUE);
        assert_eq!(s.color, Color::BLUE);
    }

    #[test]
    fn with_offset_replaces_offset() {
        let s = Shadow::ring(1.0, Color::RED).with_offset(5.0, -3.0);
        assert_eq!(s.offset_x, 5.0);
        assert_eq!(s.offset_y, -3.0);
    }

    #[test]
    fn with_blur_replaces_blur() {
        let s = Shadow::new(0.0, 0.0, 0.0, Color::BLACK).with_blur(12.0);
        assert_eq!(s.blur_radius, 12.0);
    }

    #[test]
    fn with_inset_flips_inset_flag() {
        let s = Shadow::new(0.0, 0.0, 0.0, Color::BLACK).with_inset(true);
        assert!(s.inset);
        assert!(!s.with_inset(false).inset);
    }

    #[test]
    fn is_none_for_transparent_color() {
        assert!(Shadow::new(2.0, 2.0, 4.0, Color::TRANSPARENT).is_none());
    }

    #[test]
    fn is_none_for_zero_geometry() {
        let s = Shadow::new(0.0, 0.0, 0.0, Color::BLACK);
        assert!(s.is_none());
    }

    #[test]
    fn is_visible_with_blur_only() {
        let s = Shadow::new(0.0, 0.0, 4.0, Color::BLACK);
        assert!(!s.is_none());
    }

    #[test]
    fn outset_padding_zero_for_none() {
        assert_eq!(Shadow::NONE.outset_padding(), EdgeInsets::ZERO);
    }

    #[test]
    fn outset_padding_zero_for_inset() {
        let s = Shadow::inset(0.0, 1.0, 4.0, Color::WHITE);
        assert_eq!(s.outset_padding(), EdgeInsets::ZERO);
    }

    #[test]
    fn outset_padding_inflates_by_blur_plus_spread() {
        let s = Shadow::new(0.0, 0.0, 8.0, Color::BLACK).with_spread(2.0);
        let p = s.outset_padding();
        assert_eq!(p.top, 10.0);
        assert_eq!(p.right, 10.0);
        assert_eq!(p.bottom, 10.0);
        assert_eq!(p.left, 10.0);
    }

    #[test]
    fn outset_padding_accounts_for_offset() {
        let s = Shadow::new(4.0, 6.0, 8.0, Color::BLACK);
        let p = s.outset_padding();
        // Right & bottom grow by offset; left & top shrink by offset (clamped >= 0).
        assert_eq!(p.right, 12.0);
        assert_eq!(p.bottom, 14.0);
        assert_eq!(p.left, 4.0);
        assert_eq!(p.top, 2.0);
    }

    #[test]
    fn outset_padding_clamps_negative_to_zero() {
        // Large offset can drag one side's padding negative; we clamp.
        let s = Shadow::new(20.0, 0.0, 4.0, Color::BLACK);
        let p = s.outset_padding();
        assert_eq!(p.left, 0.0);
        assert_eq!(p.right, 24.0);
    }

    #[test]
    fn scaled_doubles_geometry() {
        let s = Shadow::new(2.0, 4.0, 8.0, Color::BLACK).with_spread(1.0);
        let scaled = s.scaled(2.0);
        assert_eq!(scaled.offset_x, 4.0);
        assert_eq!(scaled.offset_y, 8.0);
        assert_eq!(scaled.blur_radius, 16.0);
        assert_eq!(scaled.spread_radius, 2.0);
        assert_eq!(scaled.color, Color::BLACK);
        assert!(!scaled.inset);
    }

    #[test]
    fn scaled_preserves_inset_flag() {
        let s = Shadow::inset(1.0, 1.0, 2.0, Color::WHITE);
        assert!(s.scaled(0.5).inset);
    }

    #[test]
    fn multiply_alpha_dampens_color() {
        let half = Shadow::new(0.0, 0.0, 4.0, Color::rgba(0, 0, 0, 200)).multiply_alpha(0.5);
        assert_eq!(half.color.a, 100);
    }
}
