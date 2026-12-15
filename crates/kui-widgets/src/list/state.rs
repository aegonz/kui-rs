//! [`ListState`]: a virtual list's position, its window and its pins.
//!
//! The position is a row and an offset within it ([`ListPos`]), not one
//! `f32` offset: at 10,000,000 rows of 20 points an `f32` step is 16
//! points, so the end clamp would miss the last row. Totals are taken in
//! `f64`, and what the port draws is the offset from the rows' base, which
//! stays under about 12,300 pitches (design 1.5 §3.1).
//!
//! Every writer moves the window's first row (`first`) with the position,
//! before the frame's Build: in dispatch (the wheel, the thumb, keys), in
//! an ingest apply, or at the produce point. `first` moves by whole steps
//! of [`STEP`] rows, so a scroll inside a step changes only the position,
//! which the port's and the bar's `Props` read (one row written). No
//! phase writes the position: like [`crate::ScrollState`]'s offset, it is
//! kept as stored and clamped where it is drawn, so a viewport that grows
//! at the end and shrinks again comes back to the same rows. The base
//! stays at least [`REBASE_ALIGN`] rows under the count, so the rows a
//! viewport grown at the end pulls the window back to are still inside
//! the body, where hit tests reach them.

use std::ops::Range;

use kui_core::cells::Local;
use kui_core::layout::{Axis, Size};
use kui_core::phase::{Lease, Lens, Marks, State, StateCx, StateId};
use kui_types::SCROLL_LAYER_RING_PT;

use crate::scroll::{
    Placed, ScrollAt, ScrollAxes, ScrollExtent, ScrollModel, ScrollReads, ScrollSteps, Shown,
};

/// Rows the window moves by: `first` changes once per `STEP` rows.
pub const STEP: u32 = 4;

/// The least overscan, in rows, on each side of the visible rows.
pub const OVERSCAN: u32 = 8;

/// How a list's window moves: `first` by whole steps of `step` rows, with
/// at least `overscan` rows realized past each side of the visible ones.
///
/// A list uses [`Window::LIST`]. A table re-keys a slot for a few cents of
/// Paint and pays its overscan on every jump, so it moves by smaller steps
/// with less overscan (design 1.5 §3.2). Either is raised by the scroll
/// layer's ring, so a step never exposes a strip with no row realized:
/// `(overscan - step + 1) * pitch >= ring`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// Rows `first` moves by, at least 1.
    pub step: u32,
    /// The least overscan, in rows, on each side of the visible rows.
    pub overscan: u32,
}

impl Window {
    /// A list's: [`STEP`] and [`OVERSCAN`].
    pub const LIST: Self = Self {
        step: STEP,
        overscan: OVERSCAN,
    };
}

impl Default for Window {
    fn default() -> Self {
        Self::LIST
    }
}

/// The most rows pinned on request ([`ListState::pin`]).
pub const PINS: usize = 4;

/// The least pitch, in points: a row is at least a device pixel at any
/// scale of 1 or more, and the window's sizing stays bounded.
pub const MIN_PITCH: f32 = 1.0;

/// The base moves when `first` leaves `[base, base + REBASE_SPAN)`...
pub(crate) const REBASE_SPAN: u32 = 8_192;
/// ...to `first` aligned down to this.
pub(crate) const REBASE_ALIGN: u32 = 4_096;
/// The body's length on the scroll axis, in rows past the base, at most.
pub const BODY_ROWS: u32 = 12_288;

/// A virtual list's position: the row at the top of the viewport and how
/// far, in points, the viewport's top is past that row's top.
///
/// Normalised so `0 <= within < pitch` at the pitch it was written with;
/// a reader clamps `within` to the pitch it draws with.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ListPos {
    /// The row at the viewport's top.
    pub row: u32,
    /// Points past that row's top.
    pub within: f32,
}

/// Where [`ListState::scroll_to`] puts a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    /// The row's top at the viewport's top.
    #[default]
    Top,
    /// The row centred in the viewport.
    Center,
    /// The row's bottom at the viewport's bottom.
    Bottom,
}

/// The rows pinned on request, each a key and the position it is at: at
/// most [`PINS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Pins {
    keys: [u64; PINS],
    positions: [u32; PINS],
    len: u8,
}

impl Pins {
    /// The pinned keys.
    pub(crate) fn keys(&self) -> &[u64] {
        &self.keys[..usize::from(self.len)]
    }

    /// The pinned rows: key and position.
    pub(crate) fn rows(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.keys().iter().copied().zip(self.positions)
    }
}

kui_core::state! {
    /// A virtual list's state: its count, pitch and gap, its position, the
    /// window's first row, the base its rows are placed from, its pins and
    /// what its port last placed.
    ///
    /// The count and the pitch live here, not in the builder: the writers
    /// in dispatch need them, and a theme switch must not change the pitch
    /// behind them. Nest it in an app state through a [`Lens`], or insert
    /// it alone ([`Lease::insert_state`]).
    pub struct ListState {
        // Props (the port, the bar's thumb).
        pub(crate) position: Local<ListPos>,
        // Build (the body): moves by its window's step only (`shape`).
        pub(crate) first: Local<u32>,
        // Measure, Place and Props: moves with hysteresis.
        pub(crate) base: Local<u32>,
        // Build, Measure, the bar.
        pub(crate) rows: Local<u32>,
        // Build, Measure, Place, Props, the bar: the pitch asked for, snapped
        // to the device grid where it is read.
        pub(crate) pitch: Local<f32>,
        // Measure, Props, the bar.
        pub(crate) gap: Local<f32>,
        // Build.
        pub(crate) pins: Local<Pins>,
        // Written in Place; read in Props and Paint only.
        pub(crate) placed: Local<Placed>,
        // `true` while the drawn position is the list's top.
        pub(crate) top: Local<bool>,
        // Build and the writers: set at `with_window`, never written after.
        pub(crate) shape: Local<Window>,
    }
}

/// `pitch` on the device grid of `scale` (at least one device pixel), or
/// `pitch` itself before the first place.
#[must_use]
pub fn snap_pitch(pitch: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        let snapped = (pitch * scale).round().max(1.0) / scale;
        if snapped.is_finite() {
            return snapped;
        }
    }
    pitch
}

/// The least pitch `pitch` snaps to at a scale of 1 or more: rounding to
/// the device grid takes at most half a device pixel off it.
pub(crate) fn pitch_floor(pitch: f32) -> f32 {
    (pitch - 0.5).max(MIN_PITCH / 2.0)
}

/// The visible rows and the overscan Build realizes the window with, for a
/// viewport of `vh` points and the pitch asked for: sized on the least
/// pitch the rows can be drawn at, so a pitch that snaps down never shows
/// more rows than the window holds. The visible rows stay under
/// [`REBASE_ALIGN`] less both overscans, which keeps the window inside the
/// body (a viewport over 4,000 rows tall shows the rest with no rows realized).
pub(crate) fn sizing(w: Window, vh: f32, pitch: f32) -> (u32, u32) {
    let o = overscan(w, pitch);
    // Both overscans under REBASE_ALIGN, or no visible row fits: a ring
    // raised past 2,048 pt at a pitch of 1 (F-420) must raise the
    // alignment with it.
    debug_assert!(
        o.saturating_mul(2) < REBASE_ALIGN,
        "an overscan of {o} rows leaves no visible row in the body (F-420)"
    );
    let v =
        visible_rows(vh, pitch_floor(pitch)).min(REBASE_ALIGN.saturating_sub(o.saturating_mul(2)));
    (v, o)
}

/// Rows the viewport of `vh` points shows at `pitch`, counting a partial
/// row at each end: none before a viewport.
pub(crate) fn visible_rows(vh: f32, pitch: f32) -> u32 {
    if vh > 0.0 && vh.is_finite() {
        // `as` saturates.
        ((vh / pitch).ceil() as u32).saturating_add(1)
    } else {
        0
    }
}

/// The overscan of window `w` for the pitch asked for: at least
/// `w.overscan`, and enough that a step never exposes part of the scroll
/// layer's ring with no row realized, `(O - step + 1) * pitch >=
/// SCROLL_LAYER_RING_PT` at any pitch it snaps to (F-429 rule 7).
pub(crate) fn overscan(w: Window, pitch: f32) -> u32 {
    overscan_for(w, pitch_floor(pitch), SCROLL_LAYER_RING_PT)
}

/// [`overscan`] for a ring of `ring` points, at a drawn pitch of at least
/// `pitch`.
pub(crate) fn overscan_for(w: Window, pitch: f32, ring: f32) -> u32 {
    let need = if ring > 0.0 && pitch > 0.0 {
        (ring / pitch).ceil() as u32
    } else {
        0
    };
    w.overscan.max((w.step - 1).saturating_add(need))
}

/// The window's first row for the top row `t`, steps of `step` rows and
/// overscan `o`: `t` aligned down to `step`, less `o`.
pub(crate) const fn first_for(t: u32, step: u32, o: u32) -> u32 {
    (t - t % step).saturating_sub(o)
}

/// The rows realized for `first`, `count`, `v` visible rows and overscan
/// `o`: `[f, f + v + 2o)` within the count, with `f` pulled back so a
/// viewport that grew at the end shows no blank strip
/// (`effective_first`, design 1.5 §3.2).
pub(crate) fn window(first: u32, count: u32, v: u32, o: u32) -> Range<u32> {
    let len = v.saturating_add(o.saturating_mul(2));
    let f = first.min(count.saturating_sub(len));
    f..f.saturating_add(len).min(count)
}

/// The base for `first` in `count` rows, from `base`: kept while `first`
/// is in `[base, base + REBASE_SPAN)`, else `first` aligned down to
/// [`REBASE_ALIGN`]; and never past `count - REBASE_ALIGN` aligned down,
/// so a window pulled back from the end (by up to `REBASE_ALIGN` rows)
/// stays at or past the base.
pub(crate) const fn rebase(base: u32, first: u32, count: u32) -> u32 {
    let base = if first < base || first - base >= REBASE_SPAN {
        first - first % REBASE_ALIGN
    } else {
        base
    };
    let cap = count.saturating_sub(REBASE_ALIGN);
    let cap = cap - cap % REBASE_ALIGN;
    if base < cap { base } else { cap }
}

/// The largest total offset, in points, for `count` rows at `pitch` with
/// `gap` and a viewport of `vh`: the last row's bottom, gap excluded, at
/// the viewport's bottom.
fn max_total(count: u32, pitch: f32, gap: f32, vh: f32) -> f64 {
    (f64::from(count) * f64::from(pitch) - f64::from(gap) - f64::from(vh)).max(0.0)
}

/// The bar's extent: the whole rows' length, not the rows placed.
#[inline]
fn bar_extent_of(viewport: Size, rows: u32, pitch: f32, gap: f32) -> ScrollExtent {
    let length = f64::from(rows) * f64::from(pitch) - f64::from(gap);
    ScrollExtent {
        content: Size::new(viewport.width, length.max(0.0) as f32),
        viewport,
    }
}

/// The total offset of `pos` at `pitch`.
fn total_of(pos: ListPos, pitch: f32) -> f64 {
    f64::from(pos.row) * f64::from(pitch) + f64::from(pos.within.clamp(0.0, pitch))
}

impl ListState {
    /// A list of `count` rows, each `pitch` points from the next, `gap`
    /// points of which are space below the row, at the top.
    ///
    /// # Panics
    ///
    /// When `pitch` is not finite and at least [`MIN_PITCH`], or `gap` is
    /// not in `[0, pitch)`.
    pub fn new<S: Send + 'static>(
        cx: &mut StateCx<'_, S>,
        count: u32,
        pitch: f32,
        gap: f32,
    ) -> Self {
        Self::at(cx, count, pitch, gap, ListPos::default())
    }

    /// [`Self::new`] at `pos`, a restored position: the frame that shows it
    /// first builds its rows (no viewport is needed for a top row).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn at<S: Send + 'static>(
        cx: &mut StateCx<'_, S>,
        count: u32,
        pitch: f32,
        gap: f32,
        pos: ListPos,
    ) -> Self {
        Self::with_window(cx, count, pitch, gap, pos, Window::LIST)
    }

    /// [`Self::at`] with window `w` in place of [`Window::LIST`].
    ///
    /// # Panics
    ///
    /// As [`Self::new`], and when `w.step` is 0.
    pub fn with_window<S: Send + 'static>(
        cx: &mut StateCx<'_, S>,
        count: u32,
        pitch: f32,
        gap: f32,
        pos: ListPos,
        w: Window,
    ) -> Self {
        assert!(w.step >= 1, "a window's step must be at least 1 row");
        assert!(
            pitch.is_finite() && pitch >= MIN_PITCH,
            "a list's pitch must be finite and at least {MIN_PITCH}, not {pitch}"
        );
        assert!(
            gap.is_finite() && (0.0..pitch).contains(&gap),
            "a list's gap must be in [0, pitch), not {gap} at pitch {pitch}"
        );
        let row = pos.row.min(count.saturating_sub(1));
        let within = if pos.within.is_finite() {
            pos.within.clamp(0.0, pitch)
        } else {
            0.0
        };
        let first = first_for(row, w.step, overscan(w, pitch));
        Self {
            position: cx.local(ListPos { row, within }),
            first: cx.local(first),
            base: cx.local(rebase(0, first, count)),
            rows: cx.local(count),
            pitch: cx.local(pitch),
            gap: cx.local(gap),
            pins: cx.local(Pins::default()),
            placed: cx.local(Placed::default()),
            top: cx.local(row == 0 && within == 0.0),
            shape: cx.local(w),
        }
    }

    /// The pitch the writers move by: snapped on the scale last placed.
    pub fn pitch_now(&mut self) -> f32 {
        let scale = self.placed.current().scale;
        snap_pitch(*self.pitch.current(), scale)
    }

    /// The viewport height last placed (`0.0` before the first place).
    pub fn viewport_now(&mut self) -> f32 {
        self.placed.current().extent.viewport.height
    }

    /// The largest total offset now.
    fn max_now(&mut self) -> f64 {
        let pitch = self.pitch_now();
        self.max_at(pitch)
    }

    /// [`Self::max_now`] at `pitch`, the pitch now, which the caller read.
    fn max_at(&mut self, pitch: f32) -> f64 {
        max_total(
            *self.rows.current(),
            pitch,
            *self.gap.current(),
            self.viewport_now(),
        )
    }

    /// The total offset drawn now, in points: the stored position clamped
    /// to the end.
    pub fn drawn_now(&mut self) -> f64 {
        let pitch = self.pitch_now();
        let max = self.max_at(pitch);
        total_of(*self.position.current(), pitch).min(max)
    }

    /// Store the position at total offset `total` (clamped to `[0, max]`),
    /// and move the window and the base with it. Marks only what changed.
    fn set_total(&mut self, marks: &mut Marks, total: f64) {
        let pitch = self.pitch_now();
        let max = self.max_at(pitch);
        self.set_total_at(marks, total, pitch, max);
    }

    /// [`Self::set_total`] with the pitch now and the largest total offset,
    /// which the caller read: a move reads each once.
    fn set_total_at(&mut self, marks: &mut Marks, total: f64, pitch: f32, max: f64) {
        let total = total.clamp(0.0, max);
        let p = f64::from(pitch);
        let rows = (total / p).floor();
        // `as` saturates; a total past u32::MAX rows is past any count.
        let row = rows as u32;
        let within = ((total - f64::from(row) * p) as f32).clamp(0.0, pitch);
        // At the pitch's edge after rounding: carry into the next row.
        let (row, within) = if within >= pitch {
            (row.saturating_add(1), 0.0)
        } else {
            (row, within)
        };
        self.position.set(marks, ListPos { row, within });
        self.move_window(marks, row);
        self.top.set(marks, total <= 0.0);
    }

    /// Move `first` (by steps) and the base (with hysteresis) for top row
    /// `row`.
    fn move_window(&mut self, marks: &mut Marks, row: u32) {
        let w = *self.shape.current();
        let o = overscan(w, *self.pitch.current());
        let first = first_for(row, w.step, o);
        self.first.set(marks, first);
        let base = rebase(*self.base.current(), first, *self.rows.current());
        self.base.set(marks, base);
    }

    /// Scroll by `dy` points (positive toward the end), from the position
    /// drawn, clamped. Returns the move drawn: `0.0` at an end (the wheel
    /// goes on to the page), or for a `dy` that is not finite.
    pub fn scroll_by(&mut self, marks: &mut Marks, dy: f32) -> f32 {
        if !dy.is_finite() {
            return 0.0;
        }
        let pitch = self.pitch_now();
        let max = self.max_at(pitch);
        let stored = total_of(*self.position.current(), pitch);
        let from = stored.min(max);
        let to = (from + f64::from(dy)).clamp(0.0, max);
        // A stored position past the end is pulled back even when the
        // drawn one does not move.
        if to != stored {
            self.set_total_at(marks, to, pitch, max);
        }
        // What is stored, not `to`: a `within` rounded to `f32` can sit a
        // hair under the end, and the next wheel there must read as no
        // move.
        (total_of(*self.position.current(), pitch).min(max) - from) as f32
    }

    /// Scroll so row `p` sits at `align` (clamped to the rows and the end).
    /// Before the first place only [`Align::Top`] is known; every align
    /// puts the row at the top then.
    pub fn scroll_to(&mut self, marks: &mut Marks, p: u32, align: Align) {
        let count = *self.rows.current();
        if count == 0 {
            return;
        }
        let p = p.min(count - 1);
        let (pitch, gap, vh) = (
            f64::from(self.pitch_now()),
            f64::from(*self.gap.current()),
            f64::from(self.viewport_now()),
        );
        let top = f64::from(p) * pitch;
        let total = if vh <= 0.0 {
            top
        } else {
            match align {
                Align::Top => top,
                Align::Center => top - (vh - (pitch - gap)) / 2.0,
                Align::Bottom => top + pitch - gap - vh,
            }
        };
        self.set_total(marks, total);
    }

    /// Scroll the least that shows row `p` with `margin_rows` rows on each
    /// side (within the rows). Returns whether it moved. The margin is
    /// capped at what fits beside the row, `(viewport - row) / 2`, so the
    /// row itself always shows (MT-D3 §3.6).
    ///
    /// Before the first place no viewport is known: it puts `p` less the
    /// margin at the top, even when `p` would have shown. A viewport
    /// shorter than one row fits no margin and shows only part of `p`.
    pub fn reveal(&mut self, marks: &mut Marks, p: u32, margin_rows: u32) -> bool {
        let vh = self.viewport_now();
        self.reveal_in(marks, p, margin_rows, vh)
    }

    /// [`Self::reveal`] against a viewport of `vh` points: for a body that
    /// knows its viewport (from the constraints it was last measured under)
    /// before the port has placed it.
    pub fn reveal_in(&mut self, marks: &mut Marks, p: u32, margin_rows: u32, vh: f32) -> bool {
        let count = *self.rows.current();
        if count == 0 {
            return false;
        }
        let p = p.min(count - 1);
        // The pitch and the end, read once for the move.
        let pitch_now = self.pitch_now();
        let max = self.max_at(pitch_now);
        let (pitch, gap, vh) = (
            f64::from(pitch_now),
            f64::from(*self.gap.current()),
            f64::from(vh.max(0.0)),
        );
        let margin_rows = if vh > 0.0 {
            // `as` saturates; a negative fit is 0.
            let fit = ((vh - (pitch - gap)) / 2.0 / pitch).floor() as u32;
            margin_rows.min(fit)
        } else {
            margin_rows
        };
        let lo = p.saturating_sub(margin_rows);
        let hi = p.saturating_add(margin_rows).min(count - 1);
        let from = total_of(*self.position.current(), pitch_now).min(max);
        let top = f64::from(lo) * pitch;
        let total = if vh <= 0.0 || top < from {
            top
        } else {
            let bottom = f64::from(hi) * pitch + pitch - gap;
            if bottom > from + vh {
                bottom - vh
            } else {
                return false;
            }
        };
        let before = *self.position.current();
        self.set_total_at(marks, total, pitch_now, max);
        *self.position.current() != before
    }

    /// Move to the fraction `f` of the list's range (`0.0` the top, `1.0`
    /// the end), clamped. A fraction that is not finite moves nothing.
    pub fn set_fraction(&mut self, marks: &mut Marks, f: f64) {
        if !f.is_finite() {
            return;
        }
        let max = self.max_now();
        self.set_total(marks, f.clamp(0.0, 1.0) * max);
    }

    /// Set the row count. A position past the new end is pulled back to it
    /// (once a viewport is placed), and the window moves with it.
    pub fn set_count(&mut self, marks: &mut Marks, count: u32) {
        if !self.rows.set(marks, count) {
            return;
        }
        let drawn = self.drawn_now();
        self.set_total(marks, drawn);
    }

    /// Keep the row of `key`, at `position`, realized while it is out of
    /// the window. A list keyed by position ([`super::ListRowsNode::keys`]
    /// not given) pins `key` = `position`. Pin a key again to give it its
    /// new position after rows move: Build names a pinned row only while
    /// the list's key at its position is still `key`, so a stale pin drops
    /// its row rather than show another item under it. The row the key
    /// focus is in needs no pin, unless the rows can move under it. Returns
    /// `false` when [`PINS`] other keys are pinned already.
    pub fn pin(&mut self, marks: &mut Marks, key: u64, position: u32) -> bool {
        let pins = *self.pins.current();
        if let Some(i) = pins.keys().iter().position(|&k| k == key) {
            if pins.positions[i] != position {
                self.pins.edit(marks, |pins| pins.positions[i] = position);
            }
            return true;
        }
        let len = usize::from(pins.len);
        if len == PINS {
            return false;
        }
        self.pins.edit(marks, |pins| {
            pins.keys[len] = key;
            pins.positions[len] = position;
            pins.len += 1;
        });
        true
    }

    /// Unpin `key`: out of the window, its row unmounts at the next Build.
    pub fn unpin(&mut self, marks: &mut Marks, key: u64) {
        let pins = *self.pins.current();
        let Some(i) = pins.keys().iter().position(|&k| k == key) else {
            return;
        };
        self.pins.edit(marks, |pins| {
            let len = usize::from(pins.len);
            pins.keys.copy_within(i + 1..len, i);
            pins.positions.copy_within(i + 1..len, i);
            pins.keys[len - 1] = 0;
            pins.positions[len - 1] = 0;
            pins.len -= 1;
        });
    }

    /// Store `pos`, `within` kept (clamped to the pitch), and move the
    /// window with it: for a container that anchors its rows by key. The
    /// row is clamped to the rows. Once a viewport is placed, a position
    /// past the end is pulled back to it, as [`Self::set_count`] does, so a
    /// later smaller viewport or more rows never release it; before the
    /// first place it is stored as it is.
    pub fn set_pos(&mut self, marks: &mut Marks, pos: ListPos) {
        let count = *self.rows.current();
        let pitch = self.pitch_now();
        let row = pos.row.min(count.saturating_sub(1));
        let within = if pos.within.is_finite() {
            pos.within.clamp(0.0, pitch)
        } else {
            0.0
        };
        let pos = ListPos { row, within };
        if self.viewport_now() > 0.0 {
            self.set_total(marks, total_of(pos, pitch));
            return;
        }
        self.position.set(marks, pos);
        self.move_window(marks, row);
        let top = self.drawn_now() <= 0.0;
        self.top.set(marks, top);
    }

    /// The stored position, read by a writer.
    pub const fn pos_now(&mut self) -> ListPos {
        *self.position.current()
    }

    /// The row count, read by a writer.
    pub const fn count_now(&mut self) -> u32 {
        *self.rows.current()
    }

    /// The rows the window holds for its first row and a viewport of `vh`
    /// points, pins aside, read by a writer: what a container that
    /// realizes its own rows realizes.
    pub fn window_for(&mut self, vh: f32) -> Range<u32> {
        let w = *self.shape.current();
        let (v, o) = sizing(w, vh, *self.pitch.current());
        window(*self.first.current(), *self.rows.current(), v, o)
    }

    /// Tracked: the row count, for a container's own body.
    #[must_use]
    pub const fn count_local(&self) -> &Local<u32> {
        &self.rows
    }

    /// Tracked: the row its body is placed from, for a container's own
    /// body, which puts row `p` at `(p - base) * pitch`.
    #[must_use]
    pub const fn base_local(&self) -> &Local<u32> {
        &self.base
    }

    /// Tracked: the pitch asked for, for a container's own body, which
    /// snaps it ([`snap_pitch`]) on its scale.
    #[must_use]
    pub const fn pitch_local(&self) -> &Local<f32> {
        &self.pitch
    }

    /// The stored position (outside the phases).
    #[must_use]
    pub fn pos(&self, lease: &Lease<'_>) -> ListPos {
        *self.position.get(lease)
    }

    /// The row count (outside the phases).
    #[must_use]
    pub fn count(&self, lease: &Lease<'_>) -> u32 {
        *self.rows.get(lease)
    }

    /// The rows the next Build realizes, pins aside, for the viewport last
    /// placed (outside the phases).
    #[must_use]
    pub fn window(&self, lease: &Lease<'_>) -> Range<u32> {
        let pitch = *self.pitch.get(lease);
        let placed = self.placed.get(lease);
        let (v, o) = sizing(*self.shape.get(lease), placed.extent.viewport.height, pitch);
        window(*self.first.get(lease), *self.rows.get(lease), v, o)
    }

    /// The pinned keys (outside the phases).
    #[must_use]
    pub fn pinned(&self, lease: &Lease<'_>) -> &[u64] {
        self.pins.get(lease).keys()
    }

    /// The position `key` is pinned at, if it is pinned (outside the
    /// phases).
    #[must_use]
    pub fn pinned_at(&self, lease: &Lease<'_>, key: u64) -> Option<u32> {
        self.pins
            .get(lease)
            .rows()
            .find(|r| r.0 == key)
            .map(|r| r.1)
    }

    /// Tracked: `true` while the drawn position is the list's top (a
    /// sticky head's shadow reads it). Place writes it, so read it in
    /// `Props` or `Paint` only (never `Build` or `Measure`), as
    /// [`crate::ScrollState::at_start`].
    #[must_use]
    pub const fn at_start(&self) -> &Local<bool> {
        &self.top
    }
}

impl ScrollModel for ListState {
    const VIEWPORT_MIN: bool = true;

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn bar_extent<R: ScrollReads>(&self, r: &R) -> ScrollExtent {
        let Placed { extent, scale, .. } = *r.local(&self.placed);
        let pitch = snap_pitch(*r.local(&self.pitch), scale);
        bar_extent_of(
            extent.viewport,
            *r.local(&self.rows),
            pitch,
            *r.local(&self.gap),
        )
    }

    /// One read of each local the two share: the bar's Props runs at
    /// every scroll.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn bar_props<R: ScrollReads>(&self, r: &R, axes: ScrollAxes) -> (ScrollExtent, [f32; 2]) {
        let Placed { extent, scale, .. } = *r.local(&self.placed);
        let pitch = snap_pitch(*r.local(&self.pitch), scale);
        let (rows, gap) = (*r.local(&self.rows), *r.local(&self.gap));
        let bar = bar_extent_of(extent.viewport, rows, pitch, gap);
        if !axes.scrolls_y() {
            return (bar, [0.0, 0.0]);
        }
        let max = max_total(rows, pitch, gap, extent.viewport.height);
        let total = total_of(*r.local(&self.position), pitch).min(max);
        let fraction = if max > 0.0 { (total / max) as f32 } else { 0.0 };
        (bar, [0.0, fraction])
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn shown<R: ScrollReads>(&self, r: &R, axes: ScrollAxes) -> Shown {
        let Placed { extent, scale, .. } = *r.local(&self.placed);
        if !axes.scrolls_y() {
            return Shown {
                offset: [0.0, 0.0],
                fraction: [0.0, 0.0],
                scale,
                viewport: extent.viewport,
            };
        }
        let pitch = snap_pitch(*r.local(&self.pitch), scale);
        let max = max_total(
            *r.local(&self.rows),
            pitch,
            *r.local(&self.gap),
            extent.viewport.height,
        );
        let total = total_of(*r.local(&self.position), pitch).min(max);
        let base = f64::from(*r.local(&self.base)) * f64::from(pitch);
        let fraction = if max > 0.0 { (total / max) as f32 } else { 0.0 };
        Shown {
            offset: [0.0, (total - base) as f32],
            fraction: [0.0, fraction],
            scale,
            viewport: extent.viewport,
        }
    }

    /// A line is a row. A page is the whole rows that fit less one, so a
    /// list that starts a row at its top goes on starting one, and a row
    /// of the page before stays in view. Rows that do not fit the viewport
    /// with their pitch are paged through as a plain scroll's content is.
    fn steps<R: ScrollReads>(&self, r: &R, _axis: Axis) -> ScrollSteps {
        let Placed { extent, scale, .. } = *r.local(&self.placed);
        let (pitch, gap) = (*r.local(&self.pitch), *r.local(&self.gap));
        let pitch = snap_pitch(pitch, scale);
        let length = extent.viewport.height;
        // A thousandth of a row forgives the division's rounding. Whole rows
        // only while a pitch fits: a row that fits with its gap left out
        // would step past the gap's share of the next row.
        let fit = ((length + gap) / pitch + 1e-3).floor();
        if fit >= 1.0 && pitch <= length + 1e-3 {
            ScrollSteps {
                line: pitch,
                page: (fit - 1.0).max(1.0) * pitch,
            }
        } else {
            ScrollSteps::of(length)
        }
    }

    fn place(&mut self, marks: &mut Marks, placed: Placed) {
        // The position stays as stored: it is clamped where it is drawn.
        // `top` follows the drawn position, which a viewport change moves
        // (read in Props and Paint only, after this Place).
        self.placed.set(marks, placed);
        let top = self.drawn_now() <= 0.0;
        self.top.set(marks, top);
    }

    fn scroll_by(&mut self, marks: &mut Marks, axes: ScrollAxes, d: [f32; 2]) -> [f32; 2] {
        if !axes.scrolls_y() {
            return [0.0, 0.0];
        }
        [0.0, Self::scroll_by(self, marks, d[1])]
    }

    fn set_fraction(&mut self, marks: &mut Marks, axis: Axis, f: f64) {
        if axis == Axis::Column {
            Self::set_fraction(self, marks, f);
        }
    }
}

impl ScrollAt for StateId<ListState> {
    type S = ListState;
    type Model = ListState;

    #[inline]
    fn state(self) -> StateId<Self::S> {
        self
    }

    #[inline]
    fn get(self, state: &Self::S) -> &ListState {
        state
    }

    #[inline]
    fn get_mut(self, state: &mut Self::S) -> &mut ListState {
        state
    }
}

impl<S: State> ScrollAt for Lens<S, ListState> {
    type S = S;
    type Model = ListState;

    #[inline]
    fn state(self) -> StateId<Self::S> {
        Lens::state(self)
    }

    #[inline]
    fn get(self, state: &Self::S) -> &ListState {
        Lens::get(self, state)
    }

    #[inline]
    fn get_mut(self, state: &mut Self::S) -> &mut ListState {
        Lens::get_mut(self, state)
    }
}
