//! What the shaped paint verbs take: a rounded fill's border, a shadow
//! and a line's stroke, in points, as plain values a widget can keep in a
//! `const` table.

use kui_records::{DashEntry, LineCap, Paint, ShadowShape, flags};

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

/// How [`crate::phase::PaintCx::stroke_line`] strokes a line: its width,
/// its caps, its dashes and whether it snaps.
///
/// [`Stroke::new`] strokes as [`crate::phase::PaintCx::draw_line`] does:
/// butt caps, solid, snapped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    /// The width in points.
    pub width: f32,
    /// How each end, and each dash's ends, are drawn.
    pub cap: LineCap,
    /// The dash pattern.
    pub dash: Dash,
    /// Whether a line horizontal or vertical on the device snaps, as
    /// [`crate::phase::PaintCx::draw_line`]'s lines do: its width to whole
    /// pixels (at least 1), its ends to pixel edges and its centre to a
    /// pixel centre (an odd width) or edge (an even one). Off, the line is
    /// drawn where it is, at its width: a chart's target line or a
    /// drawing's stroke. Other lines are never moved.
    pub snap: bool,
}

impl Stroke {
    /// A solid, butt-capped, snapped stroke `width` points wide.
    #[must_use]
    pub const fn new(width: f32) -> Self {
        Self {
            width,
            cap: LineCap::Butt,
            dash: Dash::SOLID,
            snap: true,
        }
    }

    /// The same stroke with `cap` at each end and on each dash.
    #[must_use]
    pub const fn cap(self, cap: LineCap) -> Self {
        Self { cap, ..self }
    }

    /// The same stroke dashed with `dash`.
    #[must_use]
    pub const fn dash(self, dash: Dash) -> Self {
        Self { dash, ..self }
    }

    /// The same stroke drawn where it is, never snapped.
    #[must_use]
    pub const fn unsnapped(self) -> Self {
        Self {
            snap: false,
            ..self
        }
    }

    /// The common flags its record carries: `SNAP` when it snaps.
    #[must_use]
    pub(crate) const fn flags(self) -> u32 {
        if self.snap { flags::SNAP } else { 0 }
    }
}

/// A line's dash pattern ([`Stroke::dash`]): one of the built-in ones,
/// which every window's dash table holds.
///
/// Its lengths are in widths of the line, so a pattern keeps its look at
/// any width; it starts at the line's first end with a dash, and each dash
/// takes the line's cap (a square cap grows a dash by half the width at
/// each end, a round one by a half disc).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Dash {
    /// The window's dash table id: the built-in table's index.
    id: u8,
}

impl Dash {
    /// No dashes.
    pub const SOLID: Self = Self { id: 0 };
    /// Dashes four widths long, two widths apart ([`DashEntry::DASHED`]).
    pub const DASHED: Self = Self { id: 1 };
    /// Dots one width long, one width apart ([`DashEntry::DOTTED`]). With
    /// square caps the dots close up into a solid line, and with round caps
    /// they touch: butt caps leave the gaps.
    pub const DOTTED: Self = Self { id: 2 };
    /// A dash four widths long, then a dot, two widths apart
    /// ([`DashEntry::DASH_DOT`]).
    pub const DASH_DOT: Self = Self { id: 3 };

    /// The window's dash table id the line record carries (0 is solid).
    #[must_use]
    pub(crate) const fn id(self) -> u8 {
        self.id
    }

    /// The pattern's on and off lengths, in line widths.
    #[must_use]
    pub const fn entry(self) -> DashEntry {
        DashEntry::BUILT_IN[self.id as usize]
    }
}
