//! The digit pitch: where a numeric figure's advances are whole device
//! pixels, on both of the figure's paths.
//!
//! In the hinted regime (below 1.5x, up to 24 device px: F-305) a figure's
//! glyphs raster on the pixel grid, and a fractional pitch would move a
//! column of figures by a pixel from one value to the next. There a
//! figure's advances are whole pixels: each glyph's advance rounded
//! ([`snapped_pitch`]), its pen the sum of the advances before it. The
//! numeric table's placement ([`snap_places`]) and the shaper's, for a
//! simple shape in an eligible numeric style ([`snap_shape`], in the
//! engine's shape miss), take the same rule: a figure has one geometry
//! whether its table has landed or not, and does not move when it lands.

use cosmic_text::LayoutGlyph;

use super::GlyphPlace;
use crate::TextBuffer;
use crate::buffer_cache::ShapedText;
use crate::raster::{HINTED_UP_TO_PX, UNHINTED_FROM_SCALE};

/// Whether a numeric figure's advances are whole device pixels at `scale`
/// and `device_size` (the style's size times `scale`): the regime where
/// the rasterizer hints glyphs.
#[inline]
#[must_use]
pub fn snaps_digit_pitch(scale: f32, device_size: f32) -> bool {
    scale < UNHINTED_FROM_SCALE && device_size <= HINTED_UP_TO_PX
}

/// A glyph's advance on the digit pitch: a whole pixel or more, and `0` for
/// no advance.
#[inline]
#[must_use]
pub fn snapped_pitch(w: f32) -> f32 {
    if w > 0.0 { w.round().max(1.0) } else { 0.0 }
}

/// Put `placed`, a figure a table placed, on the digit pitch.
///
/// `placed` comes from [`NumericFace::place`](super::NumericFace::place):
/// each advance becomes [`snapped_pitch`], each pen the sum of the advances
/// before it from `0`, offsets kept. Returns the right edge the furthest
/// glyph reaches.
#[inline]
pub fn snap_places(placed: &mut [GlyphPlace]) -> f32 {
    let mut x = 0.0_f32;
    let mut right = 0.0_f32;
    for glyph in placed {
        let w = snapped_pitch(glyph.w);
        glyph.x = x;
        glyph.w = w;
        right = right.max(x + w);
        x += w;
    }
    right
}

/// Put `shaped`, the engine's shape of `text`, on the digit pitch as
/// [`snap_places`] puts a table's figure, when it is a figure a table could
/// place and simple: every character a numeric code (an
/// [`ALPHABET`](super::ALPHABET) character or a mark,
/// [`NUMERIC_MARKS`](super::NUMERIC_MARKS)), one left-to-right line, whole,
/// one glyph per character, each covering its own character in order, and
/// no negative advance;
/// and when its width on the pitch is at most `limit`, if there is one (an
/// ellipsized style's width: a figure on the pitch never draws past it).
/// The pen starts where the shaper's did; offsets, the line and the height
/// stay; the width is the furthest right edge rounded up, as a table's
/// figure's is, and the first run's extent follows. Any other shape keeps
/// the shaper's geometry; a simple one its `limit` kept off the pitch is
/// marked so (`fit.off_pitch`), as the engine's cache must not serve it
/// for a request with no width, whose shape takes the pitch. Returns
/// whether the shape took the pitch.
pub(crate) fn snap_shape(
    shaped: &mut ShapedText,
    buffer: &TextBuffer,
    text: &str,
    limit: Option<f32>,
) -> bool {
    if shaped.fit.rtl || shaped.fit.wrapped || shaped.fit.truncated {
        return false;
    }
    let [run] = shaped.glyph_runs.as_mut_slice() else {
        return false;
    };
    let mut cosmic_runs = buffer.buffer().layout_runs();
    let (Some(cosmic_run), None) = (cosmic_runs.next(), cosmic_runs.next()) else {
        debug_assert!(false, "shaped runs match cosmic layout_runs");
        return false;
    };
    debug_assert_eq!(run.glyphs.len(), cosmic_run.glyphs.len());
    let Some((start, right)) = pitched_span(text, cosmic_run.glyphs.iter()) else {
        return false;
    };
    if limit.is_some_and(|limit| right.ceil() > limit) {
        shaped.fit.off_pitch = true;
        return false;
    }
    let mut x = start;
    for (glyph, cosmic) in run.glyphs.iter_mut().zip(cosmic_run.glyphs.iter()) {
        let w = snapped_pitch(cosmic.w);
        glyph.snap_to_pitch(cosmic, x, w, run.line_y, run.tag);
        x += w;
    }
    shaped.size.width = right.ceil();
    shaped.first_extent = run.extent();
    true
}

/// Where `glyphs`, one line's shape of `text`, start and reach on the digit
/// pitch: the first glyph's x and the right edge its furthest glyph
/// reaches, each advance [`snapped_pitch`] from there. `None` unless the
/// shape is one a table could place and simple ([`snap_shape`]): every
/// character a numeric code, one glyph per character, each covering its
/// own character in order, left to right, and no negative advance. The
/// ellipsis search asks it of a figure the shaper's width does not fit
/// (`fits_on_pitch` in `text_buffer.rs`), so the two agree.
pub(crate) fn pitched_span<'a>(
    text: &str,
    glyphs: impl Iterator<Item = &'a LayoutGlyph> + Clone,
) -> Option<(f32, f32)> {
    if !text.chars().all(is_code) || glyphs.clone().count() != text.chars().count() {
        return None;
    }
    let simple = (glyphs.clone())
        .zip(text.char_indices())
        .all(|(layout, (at, c))| {
            layout.start == at
                && layout.end == at + c.len_utf8()
                && !layout.level.is_rtl()
                && layout.w >= 0.0
        });
    if !simple {
        return None;
    }
    let start = glyphs.clone().next().map_or(0.0, |glyph| glyph.x);
    let (mut x, mut right) = (start, start);
    for glyph in glyphs {
        let w = snapped_pitch(glyph.w);
        right = right.max(x + w);
        x += w;
    }
    Some((start, right))
}

/// Whether `c` is a numeric code's character: an ASCII byte the codes hold,
/// or a mark's character past ASCII. Other text in a numeric style (a
/// label, a unit) never draws from a table, so it keeps the shaper's
/// geometry.
fn is_code(c: char) -> bool {
    if let Ok(byte) = u8::try_from(c)
        && byte.is_ascii()
    {
        super::alphabet_index(byte).is_some()
    } else {
        super::NUMERIC_MARKS.iter().any(|&(_, mark)| mark == c)
    }
}
