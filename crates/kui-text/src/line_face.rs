//! The face that places a style's lines.
//!
//! cosmic-text centres a line on the tallest ascent and descent among the
//! glyphs on it, fallback faces' included, so an emoji or a name in another
//! script would move the whole line it stands on. A style's line height is
//! a fixed multiple of its size, so the line needs no room made for them:
//! it stands where the style's own face puts it, as in CSS, and only the
//! ink of the other faces' glyphs reaches higher or lower.

use cosmic_text::Font;

/// What of a style's primary face places its lines: its ascent and descent
/// in ems, as cosmic-text stores a glyph's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LineFace {
    pub(crate) ascent: f32,
    pub(crate) descent: f32,
}

impl LineFace {
    /// `font`'s, at the instance it was opened at; none for a font that
    /// says no units per em.
    pub(crate) fn of(font: &Font) -> Option<Self> {
        let metrics = font.metrics();
        let upem = f32::from(metrics.units_per_em);
        (upem > 0.0).then(|| Self {
            ascent: metrics.ascent / upem,
            descent: -metrics.descent / upem,
        })
    }

    /// The baseline of a line `line_height` pixels tall whose top is at
    /// `line_top`, for text at `size` pixels: cosmic-text's `line_y`
    /// (`cosmic-text-0.19.0/src/buffer.rs`, `LayoutRunIter::next`), to the
    /// bit, for a line of this face's glyphs alone.
    #[inline]
    pub(crate) fn baseline(self, line_top: f32, size: f32, line_height: f32) -> f32 {
        let max_ascent = 0.0_f32.max(size * self.ascent);
        let max_descent = 0.0_f32.max(size * self.descent);
        let centering_offset = (line_height - (max_ascent + max_descent)) / 2.0;
        line_top + centering_offset + max_ascent
    }
}
