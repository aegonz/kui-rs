//! Fixed-column track measurement, column priority tier selection, inline
//! action-rail geometry, and numeric overflow helpers.

use kui_core::layout::Align;
use kui_core::numeric::{MAX_NUM_BYTES, Num, NumBuf};
use kui_core::phase::MeasureCx;
use kui_text::{StyleId, TextDecoration, TextShaping};
use kui_widgets::Finish;
use kui_widgets::feel::ScrollMetrics;

use crate::state::{Col, RowAction};

/// The most columns a table has: rows lay them out inline, with no heap
/// allocation.
pub const MAX_COLS: usize = 32;

/// One width for each possible [`Col::id`] (a `u8`): the table's state
/// keeps each column's width by its id ([`crate::TableState::column_width`]),
/// and a Measure reads it through the id of the column it lays out, a
/// dense read with no search and no bounds check.
pub(crate) const COL_IDS: usize = 1 << u8::BITS;

/// Maximum [`Col::chars`]: a track is sized from that many figure zeros,
/// and a formatted figure holds at most [`MAX_NUM_BYTES`] bytes.
#[expect(
    clippy::cast_possible_truncation,
    reason = "MAX_NUM_BYTES (48) fits a u8"
)]
pub(crate) const MAX_CHARS: u8 = MAX_NUM_BYTES as u8;

/// Maximum in-row action keys supported inline with zero heap allocation per row.
pub(crate) const MAX_ACTIONS: usize = 8;

/// Horizontal padding on each side of a column cell, in logical points.
pub(crate) const CELL_PAD_X: f32 = 6.0;

/// The least width, in points, a column is laid out at when it has one of
/// its own ([`crate::TableState::set_column_width`], or the head's resize
/// drag): its pads and a figure or a sort mark between them.
pub(crate) const MIN_COL_W: f32 = 2.0 * CELL_PAD_X + 12.0;

/// A column's room inside its pads: its own width's, when it has one
/// (`widths` by [`Col::id`], in points, `0` for none), else its `chars`
/// figure zeros' or its overflow mark's, the wider. Also returns that
/// natural room. The one place a Measure reads a column's width.
fn col_room(
    cx: &mut MeasureCx<'_>,
    col: &Col,
    widths: &[u16; COL_IDS],
    figures: StyleId,
) -> (f32, f32) {
    let width = widths[usize::from(col.id)];
    let natural = if col.chars == 0 {
        0.0
    } else {
        let tpl = cx.numeric(slot_zeros(col.chars), figures).size.width;
        let mark = cx.numeric(mark_num(col.chars), figures).size.width;
        tpl.max(mark)
    };
    if width == 0 {
        (natural, natural)
    } else {
        (f32::from(width).max(MIN_COL_W) - 2.0 * CELL_PAD_X, natural)
    }
}

/// Horizontal padding on each side of an auto-sized action key label.
const ACT_PAD_X: f32 = 6.0;

/// Horizontal gap between standalone action keys (grouped keys sit flush).
const ACT_GAP: f32 = 4.0;

/// The room a table keeps at its rows' right edge: [`CELL_PAD_X`], or with
/// the overlay scrollbar enough to keep the action keys and the last column
/// clear of the bar (its inset and thickness plus [`ACT_GAP`]). Presses on
/// the bar's zone are its grip's while it shows (kui-widgets' scroll grips).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Gutter {
    /// Right pad after the last key, or after the last column's own pad
    /// when the table has no keys.
    pad: f32,
}

impl Gutter {
    /// The gutter of a table that shows its scrollbar (`scrollbar`) under
    /// a look whose bar has the metrics `metrics` returns. They are read only
    /// with a scrollbar, so a table without one does not re-measure when
    /// they change. The bar's zone adds its inset and thickness as the bar
    /// draws them, each a non-negative finite length or none.
    pub(crate) fn new(scrollbar: bool, metrics: impl FnOnce() -> ScrollMetrics) -> Self {
        if scrollbar {
            let m = metrics();
            let bar_w = non_negative(m.inset) + non_negative(m.thickness);
            Self {
                pad: CELL_PAD_X.max(bar_w + ACT_GAP),
            }
        } else {
            Self { pad: CELL_PAD_X }
        }
    }
}

/// `value` if it is finite and positive, else 0 (as the scrollbar reads its
/// metrics).
const fn non_negative(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

/// Full overflow mark string (`####`), cut to narrower column tracks.
const MARK: &str = "####";

/// Em-dash drawn for [`crate::Cell::Dash`] and [`crate::Level::Blank`].
pub(crate) const DASH: &str = "—";

/// Which columns a row lays out. A table that pins its first column
/// ([`crate::Table::pinned`]) and whose columns overflow it splits each row
/// in two: the pinned column with the action keys at a fixed x, and the
/// other columns in the sideways scroll's content (from x 0, no keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pane {
    /// Every shown column and the keys: a table whose columns fit.
    Whole,
    /// The first column and the keys, at a fixed x.
    Pinned,
    /// The other columns, from x 0, with no keys.
    Main,
}

/// What a pinned table's columns take at their widths: the action rail
/// (with the gutter's pad), the pinned column's box, and both with every
/// column's box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PinnedFit {
    /// The rail's width, or what the gutter's pad adds without keys.
    pub(crate) rail: f32,
    /// The first column's box width.
    pub(crate) pinned: f32,
    /// The rail and every column's box.
    pub(crate) total: f32,
}

impl PinnedFit {
    /// The room the columns have in a row `width` wide, as
    /// [`compute_tracks_masked`] gives it.
    pub(crate) fn room(self, width: f32) -> f32 {
        (width - self.rail).max(0.0)
    }

    /// The width of the sideways scroll's port in a row `width` wide:
    /// between the pinned column and the rail.
    pub(crate) fn port(self, width: f32) -> f32 {
        port_width(self.room(width), self.pinned)
    }
}

/// The width of the sideways scroll's port: what the room leaves past the
/// pinned column's box, `pinned_x1`.
pub(crate) fn port_width(room: f32, pinned_x1: f32) -> f32 {
    (room - pinned_x1).max(0.0)
}

/// A pinned table's widths ([`PinnedFit`]): every column's box at its
/// width, as [`compute_tracks_masked`] lays them out, and the action rail.
pub(crate) fn pinned_fit(
    cx: &mut MeasureCx<'_>,
    cols: &[Col],
    widths: &[u16; COL_IDS],
    actions: &[RowAction],
    figures: StyleId,
    text: StyleId,
    gutter: Gutter,
) -> PinnedFit {
    let (_, rail) = measure_action_widths(cx, actions, text, gutter);
    let mut fit = PinnedFit {
        rail,
        pinned: 0.0,
        total: rail,
    };
    for (idx, col) in cols.iter().enumerate() {
        let (inner, _) = col_room(cx, col, widths, figures);
        let outer = inner + 2.0 * CELL_PAD_X;
        if idx == 0 {
            fit.pinned = outer;
        }
        fit.total += outer;
    }
    fit
}

/// Bitmask covering all `len` columns (`0..len`).
#[inline]
#[must_use]
pub(crate) const fn all_cols_mask(len: usize) -> u32 {
    if len == 0 {
        0
    } else if len >= MAX_COLS {
        u32::MAX
    } else {
        (1_u32 << len) - 1
    }
}

/// Precomputed layout track for one visible column, cached inside `Measure` so
/// `Paint` and hit-testing do zero column math and zero heap allocations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ColTrack {
    /// Column id passed to [`crate::CellFn`] and reported in [`crate::RowHit::col`].
    pub(crate) id: u8,
    /// Index into the table's `&'static [Col]` slice (for header titles).
    pub(crate) col_idx: u8,
    /// Left edge of the column box in row-local points.
    pub(crate) x0: f32,
    /// Right edge of the column box in row-local points.
    pub(crate) x1: f32,
    /// Horizontal anchor point inside the row (`x0 + pad + align * inner_w`).
    pub(crate) anchor_x: f32,
    /// Inner content room in logical points (`chars` zeros or overflow mark).
    pub(crate) inner_w: f32,
    /// Fixed character budget (`Col::chars`).
    pub(crate) chars: u8,
    /// Characters of the overflow mark drawn when a figure does not fit:
    /// `chars` cut to `####`, and fewer on a last column cut to the room
    /// left of the action rail, so the mark stays inside the track.
    pub(crate) mark_chars: u8,
    /// Horizontal alignment within the track.
    pub(crate) align: Align,
}

impl ColTrack {
    const EMPTY: Self = Self {
        id: 0,
        col_idx: 0,
        x0: 0.0,
        x1: 0.0,
        anchor_x: 0.0,
        inner_w: 0.0,
        chars: 0,
        mark_chars: 0,
        align: Align::Min,
    };
}

/// Precomputed layout slot for one trailing in-row action key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ActionTrack {
    /// Action id reported in [`crate::RowAct::action`].
    pub(crate) id: u8,
    /// Left edge of the action key in row-local points.
    pub(crate) x0: f32,
    /// Right edge of the action key in row-local points.
    pub(crate) x1: f32,
    /// Static label text drawn centered inside `[x0, x1]`.
    pub(crate) label: &'static str,
    /// Recipe finish column for `Part::MICRO_KEY` / `Part::GROUP_SEGMENT`.
    pub(crate) finish: Finish,
    /// Optional contiguous group id (`Part::SEGMENT_GROUP_IN_ROW`).
    pub(crate) group: Option<u8>,
}

impl ActionTrack {
    const EMPTY: Self = Self {
        id: 0,
        x0: 0.0,
        x1: 0.0,
        label: "",
        finish: Finish::Neutral,
        group: None,
    };

    /// Horizontal center of `[x0, x1]`.
    #[inline]
    #[must_use]
    pub(crate) fn center_x(&self) -> f32 {
        0.5 * (self.x0 + self.x1)
    }

    /// Width of `[x0, x1]`.
    #[inline]
    #[must_use]
    pub(crate) fn width(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }
}

/// Inline fixed-capacity track table (zero `Vec`s, zero heap allocations).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrackCache {
    tracks: [ColTrack; MAX_COLS],
    len: u8,
    actions: [ActionTrack; MAX_ACTIONS],
    actions_len: u8,
    pub(crate) total_width: f32,
    /// Where the action rail begins: the room the columns may take in a
    /// row `row_width` wide (infinite for an unbounded row).
    pub(crate) room: f32,
}

impl TrackCache {
    pub(crate) const EMPTY: Self = Self {
        tracks: [ColTrack::EMPTY; MAX_COLS],
        len: 0,
        actions: [ActionTrack::EMPTY; MAX_ACTIONS],
        actions_len: 0,
        total_width: 0.0,
        room: f32::INFINITY,
    };

    #[inline]
    pub(crate) fn as_slice(&self) -> &[ColTrack] {
        &self.tracks[..usize::from(self.len)]
    }

    #[inline]
    pub(crate) fn actions_slice(&self) -> &[ActionTrack] {
        &self.actions[..usize::from(self.actions_len)]
    }

    /// Return the action id whose `[x0, x1]` range contains `x`, if any (both
    /// ends included: at an edge two keys share, the left key wins).
    #[inline]
    #[must_use]
    pub(crate) fn action_at(&self, x: f32) -> Option<u8> {
        for act in self.actions_slice() {
            if x >= act.x0 && x <= act.x1 {
                return Some(act.id);
            }
        }
        None
    }

    /// Return the column id containing `x`, or the nearest visible column's
    /// id for an `x` in the filler, the rail's pads or the gap between keys
    /// (`0` when no columns exist).
    #[inline]
    #[must_use]
    pub(crate) fn col_at(&self, x: f32) -> u8 {
        let slice = self.as_slice();
        for track in slice {
            if x >= track.x0 && x < track.x1 {
                return track.id;
            }
        }
        if x < 0.0 {
            slice.first().map_or(0, |t| t.id)
        } else {
            slice.last().map_or(0, |t| t.id)
        }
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

/// The action keys' widths, and the width of the row's tail after the last
/// column's box: the rail (a pad, the keys and their gaps, the gutter's pad)
/// or, without keys, what the gutter's pad adds to the last column's own.
fn measure_action_widths(
    cx: &mut MeasureCx<'_>,
    actions: &[RowAction],
    text: StyleId,
    gutter: Gutter,
) -> ([f32; MAX_ACTIONS], f32) {
    assert!(
        actions.len() <= MAX_ACTIONS,
        "kui-table supports at most {MAX_ACTIONS} row actions, got {}",
        actions.len()
    );
    let mut widths = [0.0_f32; MAX_ACTIONS];
    if actions.is_empty() {
        return (widths, gutter.pad - CELL_PAD_X);
    }
    let mut rail = CELL_PAD_X;
    for (idx, act) in actions.iter().enumerate() {
        let w = if act.width.is_finite() && act.width > 0.0 {
            if !act.label.is_empty() {
                let _ = cx.text_within(act.label, text, act.width);
            }
            act.width
        } else {
            let label_w = if act.label.is_empty() {
                0.0
            } else {
                cx.text_within(act.label, text, f32::INFINITY).size.width
            };
            (label_w + 2.0 * ACT_PAD_X).max(16.0)
        };
        widths[idx] = w;
        if idx > 0 {
            let same_group = act.group.is_some() && act.group == actions[idx - 1].group;
            if !same_group {
                rail += ACT_GAP;
            }
        }
        rail += w;
    }
    rail += gutter.pad;
    (widths, rail)
}

/// Select the bitmask of columns from `cols` that fit inside `max_width`
/// alongside `actions`, dropping the lowest retention priority (highest
/// `Col::priority`, rightmost on ties) first.
///
/// Always retains at least one column when `cols` is non-empty.
#[expect(
    clippy::too_many_arguments,
    reason = "measure helper over the columns, their widths and the action rail"
)]
pub(crate) fn select_col_mask(
    cx: &mut MeasureCx<'_>,
    cols: &[Col],
    widths: &[u16; COL_IDS],
    actions: &[RowAction],
    figures: StyleId,
    text: StyleId,
    gutter: Gutter,
    max_width: f32,
) -> u32 {
    assert!(
        cols.len() <= MAX_COLS,
        "kui-table supports at most {MAX_COLS} columns, got {}",
        cols.len()
    );
    let full = all_cols_mask(cols.len());
    if cols.len() <= 1 || !max_width.is_finite() {
        return full;
    }

    let (_, rail_w) = measure_action_widths(cx, actions, text, gutter);
    let mut col_w = [0.0_f32; MAX_COLS];
    let mut total = rail_w;
    for (idx, col) in cols.iter().enumerate() {
        let (inner, _) = col_room(cx, col, widths, figures);
        let outer = inner + 2.0 * CELL_PAD_X;
        col_w[idx] = outer;
        total += outer;
    }

    let mut mask = full;
    let mut visible = cols.len();
    while total > max_width && visible > 1 {
        // Pick the visible column with the highest `priority` (lowest retention),
        // breaking ties rightmost-first so trailing columns drop cleanly.
        let mut drop_idx: Option<usize> = None;
        for (idx, col) in cols.iter().enumerate() {
            if (mask & (1_u32 << idx)) == 0 {
                continue;
            }
            let better = match drop_idx {
                None => true,
                Some(best) => col.priority >= cols[best].priority,
            };
            if better {
                drop_idx = Some(idx);
            }
        }
        let Some(idx) = drop_idx else {
            break;
        };
        mask &= !(1_u32 << idx);
        total -= col_w[idx];
        visible -= 1;
    }
    mask
}

/// Compute fixed column tracks for active columns in `col_mask` and trailing
/// `actions` in `Measure`, pre-shaping each track's overflow mark. A column
/// with a width of its own in `widths` (by its [`Col::id`]) takes it,
/// at least [`MIN_COL_W`]; one narrower than its own figures draws an
/// overflow mark cut to fit.
///
/// When `row_width` is finite, the trailing action rail ends the gutter's
/// pad inside the row's right edge, and a last column that would run into
/// the rail (a row narrower than one column and the rail) is cut to the room
/// left of it, with an overflow mark cut to fit. Below the rail's own width
/// the leftmost keys start left of the row.
///
/// `fit` names the height each style is drawn in, for the debug check: see
/// [`LineFit`].
///
/// `pane` picks the columns ([`Pane`]): [`Pane::Pinned`] lays out the
/// first column alone, with the keys where a whole row has them;
/// [`Pane::Main`] the others from x 0, with no keys and no room (its row
/// scrolls them sideways, so no column is cut).
///
/// # Panics
///
/// Panics if `cols.len() > MAX_COLS`, `actions.len() > MAX_ACTIONS`, or in
/// debug builds if a style's line height exceeds its non-zero height in
/// `fit`.
#[expect(
    clippy::too_many_arguments,
    reason = "measure helper computing inline columns + action tracks in one pass"
)]
pub(crate) fn compute_tracks_masked(
    cx: &mut MeasureCx<'_>,
    cols: &[Col],
    col_mask: u32,
    widths: &[u16; COL_IDS],
    actions: &[RowAction],
    figures: StyleId,
    text: StyleId,
    fit: LineFit,
    gutter: Gutter,
    row_width: f32,
    pane: Pane,
) -> TrackCache {
    assert!(
        cols.len() <= MAX_COLS,
        "kui-table supports at most {MAX_COLS} columns, got {}",
        cols.len()
    );
    check_line_fit(cx, figures, text, fit);

    let mut cache = TrackCache::EMPTY;
    let mut x = 0.0_f32;
    let mut out_len = 0_usize;
    for (idx, col) in cols.iter().enumerate() {
        if (col_mask & (1_u32 << idx)) == 0
            || (pane == Pane::Pinned && idx > 0)
            || (pane == Pane::Main && idx == 0)
        {
            continue;
        }
        let (inner_w, natural) = col_room(cx, col, widths, figures);
        let mark_chars = if inner_w < natural {
            fit_mark(cx, col.chars, inner_w, figures)
        } else {
            col.chars
        };
        let x0 = x;
        let x1 = x + inner_w + 2.0 * CELL_PAD_X;
        let anchor_x = x0 + CELL_PAD_X + col.align.to_factor() * inner_w;
        #[expect(clippy::cast_possible_truncation, reason = "idx < MAX_COLS (32)")]
        let col_idx = idx as u8;
        cache.tracks[out_len] = ColTrack {
            id: col.id,
            col_idx,
            x0,
            x1,
            anchor_x,
            inner_w,
            chars: col.chars,
            mark_chars,
            align: col.align,
        };
        out_len += 1;
        x = x1;
    }
    #[expect(clippy::cast_possible_truncation, reason = "out_len <= MAX_COLS (32)")]
    {
        cache.len = out_len as u8;
    }
    // The scrolled columns: no keys, and nothing to cut them to.
    if pane == Pane::Main {
        cache.total_width = x;
        return cache;
    }

    let (act_widths, rail_w) = measure_action_widths(cx, actions, text, gutter);
    let natural_total = x + rail_w;
    if row_width.is_finite() {
        // Half a point of slack: the tier sum and this one round apart.
        let room = (row_width - rail_w).max(0.0);
        cache.room = room;
        if out_len > 0 && cache.tracks[out_len - 1].x1 > room + 0.5 {
            cut_track(cx, &mut cache.tracks[out_len - 1], room, figures);
        }
    }
    if !actions.is_empty() {
        let target_w = if row_width.is_finite() {
            row_width
        } else {
            natural_total
        };
        let mut ax = target_w - rail_w + CELL_PAD_X;
        for (idx, act) in actions.iter().enumerate() {
            if idx > 0 {
                let same_group = act.group.is_some() && act.group == actions[idx - 1].group;
                if !same_group {
                    ax += ACT_GAP;
                }
            }
            let w = act_widths[idx];
            cache.actions[idx] = ActionTrack {
                id: act.id,
                x0: ax,
                x1: ax + w,
                label: act.label,
                finish: act.finish,
                group: act.group,
            };
            ax += w;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "actions.len() <= MAX_ACTIONS (8)"
        )]
        {
            cache.actions_len = actions.len() as u8;
        }
    }
    cache.total_width = natural_total;
    cache
}

/// Cut `track` to end at `x1` (not left of its start), and its overflow mark
/// to the characters that fit what is left inside its pads.
fn cut_track(cx: &mut MeasureCx<'_>, track: &mut ColTrack, x1: f32, figures: StyleId) {
    track.x1 = x1.max(track.x0);
    let inner_w = (track.x1 - track.x0 - 2.0 * CELL_PAD_X).max(0.0);
    track.inner_w = inner_w;
    track.anchor_x = track.x0 + CELL_PAD_X + track.align.to_factor() * inner_w;
    track.mark_chars = fit_mark(cx, track.chars.min(track.mark_chars), inner_w, figures);
}

/// The characters of a `chars` column's overflow mark that fit `inner_w`.
fn fit_mark(cx: &mut MeasureCx<'_>, chars: u8, inner_w: f32, figures: StyleId) -> u8 {
    let mut mark = chars.min(4);
    while mark > 0 && cx.numeric(mark_num(mark), figures).size.width > inner_w {
        mark -= 1;
    }
    mark
}

/// Pre-shape [`DASH`] and every static word in `words` at each distinct column
/// width, plus static action labels, so steady ticks hit the window's shape
/// cache with zero allocations.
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
    for act in tracks.actions_slice() {
        if !act.label.is_empty() {
            let _ = cx.text_within(act.label, text, act.width());
        }
    }
}
