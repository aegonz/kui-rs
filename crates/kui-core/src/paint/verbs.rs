//! What the shaped paint verbs take: a rounded fill's border and a
//! shadow, in points, as plain values a widget can keep in a `const`
//! table.

use kui_records::{Paint, ShadowShape};

/// A border drawn inside a rounded fill's edge
/// ([`crate::phase::PaintCx::fill_rrect_bordered`]): it never grows the
/// fill, and its inner corners are the fill's radii less its width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    /// Its colour.
    pub paint: Paint,
    /// Its width in points. Under a row of whole quarter turns the
    /// renderer rounds any positive width to whole device pixels, at least
    /// 1, so a 1 pt rim is 1 px at 1x and 1.25x and 2 px at 2x. A width
    /// that is not above 0 (NaN included) draws no border.
    pub width: f32,
}

/// A shadow: the caster's rounded rect, moved, grown and blurred.
///
/// All in points, for [`crate::phase::PaintCx::outer_shadow`] and
/// [`crate::phase::PaintCx::inset_shadow`]. A glow is one at offset 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    /// Its colour.
    pub paint: Paint,
    /// Its geometry, packed as the record stores it: how far it falls from
    /// the caster (x and y); the blur's standard deviation, half a CSS
    /// `box-shadow` blur radius (one not above 0, NaN included, is a hard
    /// edge); and how far the box grows before the blur, its non-zero radii
    /// with it (a negative spread shrinks it). A `const` packs it at
    /// compile time.
    pub shape: ShadowShape,
}

impl Shadow {
    /// A shadow in `paint` moved by `offset`, blurred by `sigma` and grown
    /// by `spread`.
    #[must_use]
    pub const fn new(paint: Paint, offset: [f32; 2], sigma: f32, spread: f32) -> Self {
        Self {
            paint,
            shape: ShadowShape::new(offset, sigma, spread),
        }
    }
}
