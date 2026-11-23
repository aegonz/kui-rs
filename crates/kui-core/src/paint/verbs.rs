//! What the shaped paint verbs take: a rounded fill's border and an outer
//! shadow, in points, as plain values a widget can keep in a `const`
//! table.

use kui_records::Paint;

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

/// An outer shadow ([`crate::phase::PaintCx::outer_shadow`]): the caster's
/// rounded rect, moved, grown and blurred, all in points. A glow is one at
/// offset 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    /// Its colour.
    pub paint: Paint,
    /// How far it falls from the caster: x and y.
    pub offset: [f32; 2],
    /// The blur's standard deviation: half a CSS `box-shadow` blur radius.
    /// A sigma not above 0 (NaN included) is a hard edge.
    pub sigma: f32,
    /// How far the box grows before the blur, its non-zero radii with it; a
    /// negative spread shrinks it.
    pub spread: f32,
}
