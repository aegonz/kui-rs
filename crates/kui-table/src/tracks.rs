//! Fixed-column track measurement, inline track cache, and numeric overflow
//! helpers.

use kui_core::layout::Align;
use kui_core::numeric::{MAX_NUM_BYTES, Num, NumBuf};
use kui_core::phase::MeasureCx;
use kui_text::{StyleId, TextDecoration, TextShaping};

use crate::state::Col;

/// Maximum columns supported inline with zero heap allocation per row.
pub(crate) const MAX_COLS: usize = 32;

/// Maximum [`Col::chars`]: a track is sized from that many figure zeros,
/// and a formatted figure holds at most [`MAX_NUM_BYTES`] bytes.
#[expect(
    clippy::cast_possible_truncation,
    reason = "MAX_NUM_BYTES (48) fits a u8"
)]
pub(crate) const MAX_CHARS: u8 = MAX_NUM_BYTES as u8;

/// Horizontal padding on each side of a column cell, in logical points.
pub(crate) const CELL_PAD_X: f32 = 6.0;

/// Full overflow mark string (`####`), cut to narrower column tracks.
const MARK: &str = "####";

/// Em-dash drawn for [`crate::Cell::Dash`] and [`crate::Level::Blank`].
pub(crate) const DASH: &str = "—";

/// Precomputed layout track for one column, cached inside `Measure` so `Paint`
/// does zero column math and zero heap allocations on ticks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ColTrack {
    /// Column id passed to [`crate::CellFn`].
    pub(crate) id: u8,
    /// Horizontal anchor point inside the row (`x0 + pad + align * inner_w`).
    pub(crate) anchor_x: f32,
    /// Inner content room in logical points (`chars` zeros or overflow mark).
    pub(crate) inner_w: f32,
    /// Fixed character budget (`Col::chars`).
    pub(crate) chars: u8,
    /// Horizontal alignment within the track.
    pub(crate) align: Align,
}

impl ColTrack {
    const EMPTY: Self = Self {
        id: 0,
        anchor_x: 0.0,
        inner_w: 0.0,
        chars: 0,
        align: Align::Min,
    };
}

/// Inline fixed-capacity track table (zero `Vec`s, zero heap allocations).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrackCache {
    tracks: [ColTrack; MAX_COLS],
    len: u8,
    pub(crate) total_width: f32,
}

impl TrackCache {
    pub(crate) const EMPTY: Self = Self {
        tracks: [ColTrack::EMPTY; MAX_COLS],
        len: 0,
        total_width: 0.0,
    };

    #[inline]
    pub(crate) fn as_slice(&self) -> &[ColTrack] {
        &self.tracks[..usize::from(self.len)]
    }
}

/// Overflow mark cut to `chars` characters (`####` for `chars >= 4`).
#[inline]
#[must_use]
pub(crate) const fn mark_text(chars: u8) -> &'static str {
    match chars {
        0 => "",
        1 => "#",
        2 => "##",
        3 => "###",
        _ => MARK,
    }
}

/// [`mark_text`] wrapped as a [`Num`] for `MeasureCx::numeric`, pre-shaping the
/// overflow mark into the window's shape cache at mount.
#[must_use]
fn mark_num(chars: u8) -> Num {
    let bytes = mark_text(chars).as_bytes();
    let buf = NumBuf::from_ascii(bytes).expect("ASCII mark within MAX_NUM_BYTES");
    Num::from_buf(buf)
}

/// `chars` ASCII zeros wrapped as a [`Num`] to measure a fixed-character column
/// track using the numeric style's tabular advance.
#[must_use]
fn slot_zeros(chars: u8) -> Num {
    const ZEROS: [u8; MAX_NUM_BYTES] = [b'0'; MAX_NUM_BYTES];
    let n = usize::from(chars).min(MAX_NUM_BYTES);
    let buf = NumBuf::from_ascii(&ZEROS[..n]).expect("ASCII zeros within MAX_NUM_BYTES");
    Num::from_buf(buf)
}

/// The heights a caller draws one line of each style in, which a debug build
/// checks each style's line height against. Zero skips that style's check.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineFit {
    /// The figures style's height: a row's for the rows, zero for the
    /// header, which draws no figure.
    pub(crate) figures: f32,
    /// The text style's height: a row's for the rows, the header's own for
    /// its titles. Zero for a hidden header, which draws no line.
    pub(crate) text: f32,
}

impl LineFit {
    /// Rows draw figures and text in `row_h`.
    pub(crate) const fn row(row_h: f32) -> Self {
        Self {
            figures: row_h,
            text: row_h,
        }
    }

    /// The header draws only its titles, in the text style, in its own
    /// height `head_h` (F-644); zero (a hidden header) checks nothing.
    pub(crate) const fn head(head_h: f32) -> Self {
        Self {
            figures: 0.0,
            text: head_h,
        }
    }
}

/// Stop a debug build when a style's line is taller than the height `fit`
/// draws it in, or when a style breaks what the table draws with it: the
/// text style must be single-line (a row draws one line, so a wrapping
/// style would draw over the next row), and the figures style numeric,
/// single-line and undecorated (so a tick draws from the numeric table and
/// never shapes or allocates in Paint). Release builds skip the probes.
fn check_line_fit(cx: &mut MeasureCx<'_>, figures: StyleId, text: StyleId, fit: LineFit) {
    if !cfg!(debug_assertions) {
        return;
    }
    if fit.figures != 0.0 {
        assert!(
            cx.text_style(figures).is_none_or(|s| {
                s.shape.shaping == TextShaping::Numeric
                    && s.shape.max_lines == 1
                    && s.decoration == TextDecoration::NONE
            }),
            "table figures style must be numeric, single-line and undecorated \
             (`TextStyle::numeric().single_line()`)"
        );
        let line = cx.numeric(Num::uint(0), figures).size.height;
        assert!(
            line <= fit.figures,
            "table figures style's line height ({line}) exceeds the height it is drawn in ({})",
            fit.figures
        );
    }
    if fit.text != 0.0 {
        assert!(
            cx.text_style(text).is_none_or(|s| s.shape.max_lines == 1),
            "table text style must be single-line (`TextStyle::single_line()`)"
        );
        let line = cx.text_within(DASH, text, f32::INFINITY).size.height;
        assert!(
            line <= fit.text,
            "table text style's line height ({line}) exceeds the height it is drawn in ({})",
            fit.text
        );
    }
}

/// Compute fixed column tracks in `Measure` and pre-shape each track's overflow
/// mark.
///
/// `fit` names the height each style is drawn in, for the debug check: see
/// [`LineFit`].
///
/// # Panics
///
/// Panics if `cols.len() > MAX_COLS`, or in debug builds if a style's line
/// height exceeds its non-zero height in `fit`.
pub(crate) fn compute_tracks(
    cx: &mut MeasureCx<'_>,
    cols: &[Col],
    figures: StyleId,
    text: StyleId,
    fit: LineFit,
) -> TrackCache {
    assert!(
        cols.len() <= MAX_COLS,
        "kui-table supports at most {MAX_COLS} columns, got {}",
        cols.len()
    );
    check_line_fit(cx, figures, text, fit);

    let mut cache = TrackCache::EMPTY;
    let mut x = 0.0_f32;
    for (idx, col) in cols.iter().enumerate() {
        let template_w = if col.chars == 0 {
            0.0
        } else {
            let tpl = cx.numeric(slot_zeros(col.chars), figures).size.width;
            let mark = cx.numeric(mark_num(col.chars), figures).size.width;
            tpl.max(mark)
        };
        let inner_w = template_w;
        let anchor_x = x + CELL_PAD_X + col.align.to_factor() * inner_w;
        cache.tracks[idx] = ColTrack {
            id: col.id,
            anchor_x,
            inner_w,
            chars: col.chars,
            align: col.align,
        };
        x += inner_w + 2.0 * CELL_PAD_X;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "cols.len() <= MAX_COLS (32)"
    )]
    {
        cache.len = cols.len() as u8;
    }
    cache.total_width = x;
    cache
}

/// Pre-shape [`DASH`] and every static word in `words` at each distinct column
/// width so steady ticks hit the window's shape cache with zero allocations.
pub(crate) fn preshape_words(
    cx: &mut MeasureCx<'_>,
    tracks: &TrackCache,
    words: &[&str],
    text: StyleId,
) {
    let mut widths = [0.0_f32; MAX_COLS];
    let mut n = 0_usize;
    for track in tracks.as_slice() {
        let w = track.inner_w;
        if !widths[..n]
            .iter()
            .any(|&seen| seen.to_bits() == w.to_bits())
        {
            widths[n] = w;
            n += 1;
            let _ = cx.text_within(DASH, text, w);
            for &word in words {
                if !word.is_empty() {
                    let _ = cx.text_within(word, text, w);
                }
            }
        }
    }
}
