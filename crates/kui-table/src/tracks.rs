//! Fixed-column track measurement, inline track cache, and numeric overflow
//! helpers (MT-D3 §3.4).

use kui_core::layout::Align;
use kui_core::numeric::{MAX_NUM_BYTES, Num, NumBuf};
use kui_core::phase::MeasureCx;
use kui_text::StyleId;

use crate::state::Col;

/// Maximum columns supported inline with zero heap allocation per row.
pub(crate) const MAX_COLS: usize = 32;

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

/// Compute fixed column tracks in `Measure` and pre-shape each track's overflow
/// mark.
///
/// `line_h` is the height the caller draws one line of each style in: a row's
/// `row_h` for the rows, the header's own height for the header. A zero
/// height (a hidden header) draws no line, so it skips the check.
///
/// # Panics
///
/// Panics if `cols.len() > MAX_COLS`, or in debug builds if `line_h` is not
/// zero and either style's line height exceeds it.
pub(crate) fn compute_tracks(
    cx: &mut MeasureCx<'_>,
    cols: &[Col],
    figures: StyleId,
    text: StyleId,
    line_h: f32,
) -> TrackCache {
    assert!(
        cols.len() <= MAX_COLS,
        "kui-table supports at most {MAX_COLS} columns, got {}",
        cols.len()
    );

    let fig_probe = cx.numeric(Num::uint(0), figures);
    let text_probe = cx.text_within(DASH, text, f32::INFINITY);
    debug_assert!(
        line_h == 0.0 || (fig_probe.size.height <= line_h && text_probe.size.height <= line_h),
        "table style line height (figures={}, text={}) exceeds its line height ({line_h})",
        fig_probe.size.height,
        text_probe.size.height
    );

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
