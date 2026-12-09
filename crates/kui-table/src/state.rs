//! Table state, data contract types, and writers.

use std::fmt;

use kui_core::cells::Local;
use kui_core::input::Stamp;
use kui_core::layout::Align;
use kui_core::numeric::Num;
use kui_core::phase::{
    Action, Lease, Lens, LensAt, Marks, Rd, State, StateCx, StateId, Untracked, lane,
};
use kui_core::time::FrameInstant;
use kui_widgets::{Finish, InlineText, ScrollAt, ScrollState, Tone};

/// The app's id for a row: a record, a list entry, an inventory item.
///
/// Shares the `u32` domain of [`LensAt`] so [`Source::at`] names any single row
/// directly for `Label::of` or other cell readers.
pub type RowKey = u32;

/// Sentinel indicating no row: an unused slot or the missing side of a rung.
pub const NO_KEY: RowKey = u32::MAX;

/// Maximum mounted slot count accepted by [`TableState::new`].
///
/// The cap is a seam, not a feature: it bounds today's body, which mounts
/// one node per slot. The virtual list and the virtual table replace that
/// body with one node fed by row blocks, and the cap goes with it. Do not
/// build on the number.
pub const MAX_SLOTS: u16 = 1_024;

/// What one table cell displays: `Copy` and stack-resident.
///
/// A tick that draws [`Self::Num`], [`Self::Word`], [`Self::Dash`] or
/// [`Self::Empty`] shapes and allocates nothing in Paint. [`Self::Text`] is
/// the exception: a string the window's shape cache has not seen is shaped,
/// and allocates, in the Paint that first draws it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cell {
    /// Formatted numeric figure (zero-shape, zero-allocation numeric path).
    Num(Num, Tone),
    /// Index into the table's static word table, pre-shaped at mount.
    Word(u8, Tone),
    /// Event-rate inline text (ellipsizes at the column track's edge).
    ///
    /// Each new string costs one shape, with its allocations, in the slot's
    /// Paint; a string seen before is a shape-cache hit. Use it for values
    /// that change at event rate (a status line, a label typed by the user),
    /// not for values that tick: a ticking value in the numeric alphabet (a
    /// clock, a count, a code of digits) draws through [`Self::Num`] with
    /// [`Num::from_buf`], which never shapes, and a value from a short fixed
    /// list draws through [`Self::Word`].
    Text(InlineText<24>, Tone),
    /// Missing value (`"—"` in muted-dim stale ink).
    Dash,
    /// Blank cell (draws nothing).
    Empty,
}

/// What one mounted slot shows: up to two row keys (one per band) plus an
/// optional head cell that comes from structure rather than a row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    /// Row keys for band 0 and band 1 (`NO_KEY` when absent).
    pub keys: [RowKey; 2],
    /// Structural head cell (leading column or ladder centre); kept even when
    /// the row's ink level is [`Level::Blank`].
    pub head: Cell,
}

impl Slot {
    /// An empty slot with no row keys and no head cell.
    pub const EMPTY: Self = Self {
        keys: [NO_KEY, NO_KEY],
        head: Cell::Empty,
    };

    /// A single-band row slot displaying `key` with no structural head cell.
    #[must_use]
    pub const fn row(key: RowKey) -> Self {
        Self {
            keys: [key, NO_KEY],
            head: Cell::Empty,
        }
    }

    /// A single-band row slot displaying `key` with a structural `head` cell
    /// in column 0.
    #[must_use]
    pub const fn row_with_head(key: RowKey, head: Cell) -> Self {
        Self {
            keys: [key, NO_KEY],
            head,
        }
    }

    /// A two-band rung slot displaying `left` and `right` around `head`.
    #[must_use]
    pub const fn rung(left: RowKey, right: RowKey, head: Cell) -> Self {
        Self {
            keys: [left, right],
            head,
        }
    }
}

/// The selection: a row by key and its band, never a slot index.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Cursor {
    /// Selected row key, or `None` when nothing is selected.
    pub key: Option<RowKey>,
    /// Selected band (`0` for a single-band table; `0` or `1` for a ladder).
    pub band: u8,
}

/// One slot's table-owned looks (1 byte), maintained by [`TableState`] writers:
/// selected band, side of the pivot, and pivot edges above/below.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SlotLook(u8);

const _: () = assert!(size_of::<SlotLook>() == 1);

impl SlotLook {
    /// No selection, no pivot side, no pivot edge.
    pub const NONE: Self = Self(0);

    const SEL_MASK: u8 = 0b0000_0011;
    #[allow(
        dead_code,
        reason = "pivot side bits reserved for ladder tinting (MT-17)"
    )]
    const SIDE_MASK: u8 = 0b0000_1100;
    const EDGE_ABOVE: u8 = 0b0001_0000;
    const EDGE_BELOW: u8 = 0b0010_0000;

    /// The selected band on this slot, if any (`Some(0)` or `Some(1)`).
    #[must_use]
    pub const fn selected_band(self) -> Option<u8> {
        match self.0 & Self::SEL_MASK {
            1 => Some(0),
            2 => Some(1),
            _ => None,
        }
    }

    /// Copy of `self` with its selected band updated.
    #[must_use]
    pub(crate) const fn with_selected(self, band: Option<u8>) -> Self {
        let bits = match band {
            Some(0) => 1,
            Some(1) => 2,
            _ => 0,
        };
        Self((self.0 & !Self::SEL_MASK) | bits)
    }

    /// Whether the pivot edge sits above this slot.
    #[must_use]
    pub const fn pivot_above(self) -> bool {
        (self.0 & Self::EDGE_ABOVE) != 0
    }

    /// Whether the pivot edge sits below this slot.
    #[must_use]
    pub const fn pivot_below(self) -> bool {
        (self.0 & Self::EDGE_BELOW) != 0
    }

    /// Raw side bits (`0` none, `1` above pivot, `2` below pivot).
    #[allow(dead_code, reason = "used by ladder tinting (MT-17)")]
    #[must_use]
    pub(crate) const fn pivot_side(self) -> u8 {
        (self.0 & Self::SIDE_MASK) >> 2
    }
}

/// What the table-owned hover or selection node draws over: a mounted slot
/// index, band, pressed bit, and hovered/pressed action id
/// (never pixel coordinates). Crate-private.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlotRect {
    pub(crate) slot: u16,
    pub(crate) band: u8,
    pub(crate) pressed: bool,
    /// Hovered or pressed row action's id (`None` over the row body). Any
    /// `u8` is a valid id, so no value stands for "none".
    pub(crate) action: Option<u8>,
}

impl SlotRect {
    pub(crate) const NONE: Self = Self {
        slot: u16::MAX,
        band: 0,
        pressed: false,
        action: None,
    };
}

/// Argument delivered to [`crate::Table::on_activate`] on a same-key double
/// click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowHit {
    /// Key of the activated row.
    pub key: RowKey,
    /// Band (`0` for a single-band table; `0` or `1` for a ladder).
    pub band: u8,
    /// Column id under the pointer at the press down: for a press in the
    /// filler, the action rail's pads or the gap between keys, the nearest
    /// visible column's (there is no "no column" value).
    pub col: u8,
    /// Input stamp of the activating press's pointer-down event so an app can
    /// enforce its own settle window.
    pub stamp: Stamp,
}

/// Argument delivered to [`crate::Table::on_action`] when a row action micro
/// key is clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowAct {
    /// Key of the row whose action fired.
    pub key: RowKey,
    /// Action id (`RowAction::id`) of the clicked key.
    pub action: u8,
    /// Input stamp of the press's pointer-down event.
    pub stamp: Stamp,
}

/// What initiated a table-made selection change reported by [`Picked`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// Selection changed by pointer down on a row.
    Pointer,
    /// Selection changed by keyboard navigation on a focused table.
    Key,
}

/// Argument delivered to [`crate::Table::on_pick`] after a selection the table
/// itself made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picked {
    /// The newly selected cursor.
    pub cursor: Cursor,
    /// Whether the selection came from pointer or keyboard input.
    pub by: By,
}

/// Descriptor for one trailing in-row action key mounted via
/// [`crate::Table::row_actions`].
///
/// Standalone actions (`group: None`) draw [`kui_widgets::Part::MicroKey`] on
/// the hovered row; contiguous actions sharing `group: Some(g)` draw inside a
/// [`kui_widgets::Part::SegmentGroupInRow`] cushion with positioned
/// [`kui_widgets::Part::GroupSegment`] keys. Non-hovered rows draw only the
/// static label ink (zero shadows/recipes on ticks).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowAction {
    /// Action id reported in [`RowAct::action`].
    pub id: u8,
    /// Short static label drawn inside the key (pre-shaped at mount).
    pub label: &'static str,
    /// Fixed key width in logical points (`0.0` sizes from label + padding).
    pub width: f32,
    /// Part finish column for the key's recipe.
    pub finish: Finish,
    /// Optional contiguous group id for [`kui_widgets::Part::SegmentGroupInRow`].
    pub group: Option<u8>,
}

impl RowAction {
    /// Standalone neutral micro key with auto width from `label`.
    #[must_use]
    pub const fn new(id: u8, label: &'static str) -> Self {
        Self {
            id,
            label,
            width: 0.0,
            finish: Finish::Neutral,
            group: None,
        }
    }

    /// Fixed logical width in points (`0.0` restores label-sized auto width).
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Recipe finish column (`Neutral`, `Primary`, `Positive`, `Negative`, `Warning`).
    #[must_use]
    pub const fn finish(mut self, finish: Finish) -> Self {
        self.finish = finish;
        self
    }

    /// Group this action with contiguous actions sharing the same `group` id
    /// inside a [`kui_widgets::Part::SegmentGroupInRow`] cushion.
    #[must_use]
    pub const fn group(mut self, group: u8) -> Self {
        self.group = Some(group);
        self
    }
}

mod sealed {
    pub trait Sealed {}
}

/// Sealed action slot carried by [`crate::Table`]: either `()` (no callback) or
/// a [`kui_core::phase::Action`] taking `Arg`.
pub trait TableAction<Arg>: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Fire this action through `lease` with `arg` (no-op for `()`).
    fn fire(self, lease: &mut Lease<'_>, arg: Arg);
}

impl sealed::Sealed for () {}
impl<Arg> TableAction<Arg> for () {
    #[inline]
    fn fire(self, _lease: &mut Lease<'_>, _arg: Arg) {}
}

impl<S: State, M: Copy + PartialEq + Send + 'static, Arg: 'static> sealed::Sealed
    for Action<S, M, Arg>
{
}
impl<S: State, M: Copy + PartialEq + Send + 'static, Arg: 'static> TableAction<Arg>
    for Action<S, M, Arg>
{
    #[inline]
    fn fire(self, lease: &mut Lease<'_>, arg: Arg) {
        lease.fire(&self, arg);
    }
}

/// Whether a [`TableState::select`] or reveal found a mounted slot for its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// Mounted slot index displaying the key.
    Yes(u16),
    /// No mounted slot currently displays the key.
    No,
}

/// Where the ladder's pivot line sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pivot {
    /// No pivot line.
    #[default]
    None,
    /// Above the slot showing this key.
    Above(RowKey),
    /// Below the last live slot.
    End,
}

/// Fixed column descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Col {
    /// App-defined column id passed to [`CellFn`].
    pub id: u8,
    /// Column header title.
    pub title: &'static str,
    /// Fixed width in tabular characters (figures wider than this draw `####`).
    pub chars: u8,
    /// Horizontal alignment within the column track.
    pub align: Align,
    /// Retention priority (`0` highest, higher numbers hidden first in narrow tiers).
    pub priority: u8,
}

/// Event-rate visual state of a row returned by [`InkFn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RowInk {
    /// Visual liveliness/generation level of the row.
    pub level: Level,
    /// Optional opt-in alert fill deadline (requires `.alerts(true)` on [`crate::Table`]).
    pub alert_until: Option<FrameInstant>,
}

/// Visual level of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    /// Normal live figures and words tinted by each cell's [`Tone`].
    #[default]
    Live,
    /// Dimmed non-live tier (`Token::Muted`).
    Muted,
    /// Stale link (`Token::MutedDim` plus `Part::RowMark` in `Finish::Warning`).
    Stale,
    /// Row is not at the source's generation: `"—"` in every row-sourced column
    /// (head kept), and [`CellFn`] is never called. A blank row draws no
    /// stale edge mark, even with the link down: [`RowInk`] carries one
    /// level, so a row that is both blank and stale draws as blank.
    Blank,
}

/// Pure cell formatter over a copied row value.
pub type CellFn<R> = fn(&R, col: u8) -> Cell;

/// Event-rate ink classifier reading only event-rate cells (link state,
/// generations) through `rd`.
pub type InkFn<S, R> = fn(&Rd<'_, lane::Paint>, &S, &R) -> RowInk;

/// Untracked bookkeeping inside [`TableState`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Book {
    pub(crate) row_h: f32,
    pub(crate) selected_slot: Option<u16>,
    #[allow(dead_code, reason = "used by set_pivot/ladder in MT-17")]
    pub(crate) pivot: Pivot,
    #[allow(dead_code, reason = "used by set_pivot/ladder in MT-17")]
    pub(crate) pivot_slot: Option<u16>,
    pub(crate) pointer_slot: Option<u16>,
}

kui_core::state! {
    /// A table's own cells, nested inside the state the app's ingest applies
    /// own so applies, reducers, and handlers call the same writers.
    pub struct TableState {
        slots: Box<[Local<Slot>]>,
        looks: Box<[Local<SlotLook>]>,
        count_cell: Local<u16>,
        more_cell: Local<u32>,
        has_more_cell: Local<bool>,
        cursor_cell: Local<Cursor>,
        band: Local<u8>,
        scroll: ScrollState,
        sel_rect: Local<SlotRect>,
        hover_rect: Local<SlotRect>,
        pivot_at: Local<u16>,
        row_h_cell: Local<f32>,
        book: Untracked<Book>,
    }
}

impl TableState {
    /// Allocate state for up to `slots` mounted rows (at most [`MAX_SLOTS`],
    /// `1,024`) of `row_h` logical points each.
    ///
    /// Mount about as many slots as can be seen: every mounted slot is a
    /// node that repaints on its own row's ticks whether it is in view or
    /// not, so slots far past the viewport cost Paint and buy nothing. This
    /// holds until the virtual list and virtual table mount only the rows
    /// in view.
    ///
    /// # Panics
    ///
    /// Panics if `slots > MAX_SLOTS` or `row_h` is not finite and strictly
    /// positive.
    #[must_use]
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>, slots: u16, row_h: f32) -> Self {
        assert!(
            slots <= MAX_SLOTS,
            "TableState::new: slots ({slots}) exceeds MAX_SLOTS ({MAX_SLOTS})"
        );
        assert!(
            row_h.is_finite() && row_h > 0.0,
            "TableState::new: row_h ({row_h}) must be finite and > 0"
        );
        let n = usize::from(slots);
        let slot_cells = (0..n).map(|_| cx.local(Slot::EMPTY)).collect();
        let look_cells = (0..n).map(|_| cx.local(SlotLook::NONE)).collect();
        Self {
            slots: slot_cells,
            looks: look_cells,
            count_cell: cx.local(0),
            more_cell: cx.local(0),
            has_more_cell: cx.local(false),
            cursor_cell: cx.local(Cursor::default()),
            band: cx.local(0),
            scroll: ScrollState::new(cx),
            sel_rect: cx.local(SlotRect::NONE),
            hover_rect: cx.local(SlotRect::NONE),
            pivot_at: cx.local(u16::MAX),
            row_h_cell: cx.local(row_h),
            book: Untracked::new(Book {
                row_h,
                selected_slot: None,
                pivot: Pivot::None,
                pivot_slot: None,
                pointer_slot: None,
            }),
        }
    }

    /// Replace the live slots from `rows` (up to the mounted slot capacity) and
    /// record `total` rows available in the underlying model.
    ///
    /// Only slots whose [`Slot`] actually changed are marked. An append at the
    /// end marks only the appended slot and `count`; a same-count reorder marks
    /// only the changed slots and leaves `count` unmarked. The cursor's key is
    /// never modified; its selected look moves to whichever slot now shows it.
    ///
    /// # Panics
    ///
    /// In debug builds, panics if the same non-[`NO_KEY`] row key appears twice
    /// across the live slots.
    pub fn set_rows(
        &mut self,
        marks: &mut Marks,
        rows: impl IntoIterator<Item = Slot>,
        total: u32,
    ) {
        // Capture pointer-stable insert anchor before mutating slots: engage
        // when the shown offset is > 0 or the pointer is over a row.
        // The offset shown is clamped to the table's own content as the
        // last writer left it (its rows and the "+N more" footer row), not
        // to the extent the port last placed: a second writer in the same
        // frame reads the first one's rows.
        let old_count = *self.count_cell.current();
        let old_more = *self.has_more_cell.current();
        let row_h = self.book.get_mut().row_h;
        let stored_y = self.scroll.stored_y();
        let shown_y = self.own_shown_y(old_count, old_more);
        let anchor = self.insert_anchor(old_count, shown_y);

        let cap = self.slots.len();
        let mut written: usize = 0;

        #[cfg(debug_assertions)]
        let mut seen_keys = [NO_KEY; (MAX_SLOTS as usize) * 2];
        #[cfg(debug_assertions)]
        let mut seen_len: usize = 0;

        for slot in rows.into_iter().take(cap) {
            #[cfg(debug_assertions)]
            for key in slot.keys {
                if key != NO_KEY {
                    seen_keys[seen_len] = key;
                    seen_len += 1;
                }
            }
            self.slots[written].set(marks, slot);
            written += 1;
        }

        #[cfg(debug_assertions)]
        {
            let slice = &mut seen_keys[..seen_len];
            slice.sort_unstable();
            for pair in slice.windows(2) {
                assert_ne!(
                    pair[0], pair[1],
                    "TableState::set_rows: duplicate RowKey {} across live slots",
                    pair[0]
                );
            }
        }

        for slot in &mut self.slots[written..] {
            slot.set(marks, Slot::EMPTY);
        }

        #[expect(
            clippy::cast_possible_truncation,
            reason = "written <= MAX_SLOTS (1024)"
        )]
        let count = written as u16;
        self.count_cell.set(marks, count);
        let more = total.saturating_sub(u32::from(count));
        self.more_cell.set(marks, more);
        // Rows' height reads only whether a footer row shows, so a new total
        // repaints the footer and measures nothing.
        self.has_more_cell.set(marks, more > 0);

        // Apply pointer-stable insert anchor: keep the anchor key at its
        // screen y by shifting scroll offset by whole rows. The offset is
        // clamped to the new rows' end and written whenever it differs from
        // the stored one, so an offset past the end is never kept for later
        // growth to release, and the pointer and hover move by the rows the
        // port really scrolls.
        let mut moved_rows = 0_i32;
        if let Some(max_y) = self.own_max_y(count, more > 0) {
            let delta_slots = anchor
                .and_then(|(old_slot, anchor_key, band)| {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "old_slot < MAX_SLOTS (1024)"
                    )]
                    let near = old_slot as u16;
                    let new_slot = self.find_key_near(count, anchor_key, band, near)?;
                    Some(i32::from(new_slot) - i32::from(near))
                })
                .unwrap_or(0);
            #[expect(
                clippy::cast_precision_loss,
                reason = "delta_slots is within -1024..=1024, exact in f32"
            )]
            let next_y = (shown_y + (delta_slots as f32) * row_h).clamp(0.0, max_y);
            if next_y != stored_y {
                // The table's port scrolls vertically only: x is drawn as 0
                // whatever is stored.
                self.scroll.set_offset_in(marks, 0.0, next_y);
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "whole rows within -1024..=1024"
            )]
            {
                moved_rows = ((next_y - shown_y) / row_h).round() as i32;
            }
        }

        // The pointer stays put on screen, so after an anchored move it is
        // over the slot the offset moved by, and the hover goes with it. A
        // slot past `count`, or one that shows no key in the hover's band,
        // has no hover; a slot under a resting pointer that shows a key
        // again has one. A clamp that moves the offset by part of a row
        // shifts them by the nearest whole row, which can be one off until
        // the next pointer event (the pointer's place in its row is not
        // kept).
        let shifted = |slot: u16| {
            u16::try_from(i32::from(slot) + moved_rows)
                .ok()
                .filter(|&s| s < count)
        };
        let pointer = self.book.get_mut().pointer_slot.and_then(shifted);
        self.book.get_mut().pointer_slot = pointer;
        let hover = *self.hover_rect.current();
        let next_hover = if hover.slot == u16::MAX {
            match pointer {
                Some(slot) if self.slot_shows_key(slot, 0) => SlotRect {
                    slot,
                    ..SlotRect::NONE
                },
                _ => SlotRect::NONE,
            }
        } else {
            match shifted(hover.slot) {
                Some(slot) if self.slot_shows_key(slot, hover.band) => SlotRect { slot, ..hover },
                _ => SlotRect::NONE,
            }
        };
        self.set_hover(marks, next_hover);

        // Re-track the cursor key's slot without changing `cursor`.
        let cur = *self.cursor_cell.current();
        let new_slot = self.find_key_in_band(count, cur.key, cur.band);
        self.update_selected_slot(marks, new_slot, cur.band);
    }

    /// Select `(key, band)`, marking only the old and new selected slots'
    /// looks, `cursor`, and `sel_rect`.
    ///
    /// Returns [`Shown::Yes`] with the slot index if a live slot displays
    /// `key` in `band`, or [`Shown::No`] otherwise (the cursor is still
    /// updated, and no slot is highlighted).
    pub fn select(&mut self, marks: &mut Marks, key: Option<RowKey>, band: u8) -> Shown {
        let normalized = key.filter(|&k| k != NO_KEY);
        self.cursor_cell.set(
            marks,
            Cursor {
                key: normalized,
                band,
            },
        );
        let count = *self.count_cell.current();
        let new_slot = self.find_key_in_band(count, normalized, band);
        self.update_selected_slot(marks, new_slot, band);
        match new_slot {
            Some(slot) => Shown::Yes(slot),
            None => Shown::No,
        }
    }

    /// Read the current [`Cursor`] outside the phases.
    #[must_use]
    pub fn cursor(&self, lease: &Lease<'_>) -> Cursor {
        *self.cursor_cell.get(lease)
    }

    /// Return the mounted slot index currently showing `key` (in either band),
    /// or `None` if `key` is [`NO_KEY`] or not among the live slots.
    #[must_use]
    pub fn slot_of(&self, lease: &Lease<'_>, key: RowKey) -> Option<u16> {
        if key == NO_KEY {
            return None;
        }
        let count = usize::from(*self.count_cell.get(lease));
        for (idx, cell) in self.slots[..count].iter().enumerate() {
            let slot = cell.get(lease);
            if slot.keys[0] == key || slot.keys[1] == key {
                #[expect(clippy::cast_possible_truncation, reason = "idx < MAX_SLOTS")]
                return Some(idx as u16);
            }
        }
        None
    }

    /// Read the selected look of `slot` outside the phases.
    #[must_use]
    pub fn look_of(&self, lease: &Lease<'_>, slot: u16) -> Option<SlotLook> {
        self.looks.get(usize::from(slot)).map(|c| *c.get(lease))
    }

    /// Read the live row count outside the phases.
    #[must_use]
    pub fn count(&self, lease: &Lease<'_>) -> u16 {
        *self.count_cell.get(lease)
    }

    /// Read the overflow row count (`total - count`) outside the phases.
    #[must_use]
    pub fn more(&self, lease: &Lease<'_>) -> u32 {
        *self.more_cell.get(lease)
    }

    /// Fixed mounted slot capacity chosen at [`TableState::new`].
    #[must_use]
    pub const fn slots_len(&self) -> u16 {
        #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS (1024)")]
        {
            self.slots.len() as u16
        }
    }

    /// Immutable row height cell (written once at [`TableState::new`]).
    #[must_use]
    pub(crate) const fn row_h_local(&self) -> &Local<f32> {
        &self.row_h_cell
    }

    pub(crate) fn slots_slice(&self) -> &[Local<Slot>] {
        &self.slots
    }

    pub(crate) const fn count_local(&self) -> &Local<u16> {
        &self.count_cell
    }

    pub(crate) const fn more_local(&self) -> &Local<u32> {
        &self.more_cell
    }

    pub(crate) const fn has_more_local(&self) -> &Local<bool> {
        &self.has_more_cell
    }

    pub(crate) const fn hover_rect_local(&self) -> &Local<SlotRect> {
        &self.hover_rect
    }

    /// The hover rect as the last writer left it.
    pub(crate) fn hover_current(&mut self) -> SlotRect {
        *self.hover_rect.current()
    }

    /// Drop the pointer slot and the hover: a fresh mount has not seen the
    /// pointer yet.
    pub(crate) fn forget_pointer(&mut self, marks: &mut Marks) {
        self.book.get_mut().pointer_slot = None;
        self.set_hover(marks, SlotRect::NONE);
    }

    pub(crate) fn set_hover(&mut self, marks: &mut Marks, next: SlotRect) {
        self.hover_rect.edit_if(marks, |cur| {
            if *cur == next {
                ((), false)
            } else {
                *cur = next;
                ((), true)
            }
        });
    }

    pub(crate) fn clear_hover_if_slot(&mut self, marks: &mut Marks, slot: u16) {
        self.hover_rect.edit_if(marks, |cur| {
            if cur.slot == slot {
                *cur = SlotRect::NONE;
                ((), true)
            } else {
                ((), false)
            }
        });
    }

    pub(crate) fn clear_hover_pressed_if_slot(&mut self, marks: &mut Marks, slot: u16) {
        self.hover_rect.edit_if(marks, |cur| {
            if cur.slot == slot && cur.pressed {
                cur.pressed = false;
                ((), true)
            } else {
                ((), false)
            }
        });
    }

    /// Whether live slot `slot` shows a key in `band`.
    fn slot_shows_key(&mut self, slot: u16, band: u8) -> bool {
        self.slots[usize::from(slot)].current().keys[usize::from(band.min(1))] != NO_KEY
    }

    pub(crate) fn set_pointer_slot(&mut self, slot: u16) {
        self.book.get_mut().pointer_slot = Some(slot);
    }

    pub(crate) fn clear_pointer_slot(&mut self, slot: u16) {
        let book = self.book.get_mut();
        if book.pointer_slot == Some(slot) {
            book.pointer_slot = None;
        }
    }

    pub(crate) fn slot_key_current(&mut self, slot: u16, band: u8) -> RowKey {
        let idx = usize::from(slot);
        let b = usize::from(band);
        if idx < self.slots.len() && b < 2 {
            self.slots[idx].current().keys[b]
        } else {
            NO_KEY
        }
    }

    pub(crate) fn cursor_current(&mut self) -> Cursor {
        *self.cursor_cell.current()
    }

    pub(crate) const fn scroll_ref(&self) -> &ScrollState {
        &self.scroll
    }

    pub(crate) const fn scroll_mut(&mut self) -> &mut ScrollState {
        &mut self.scroll
    }

    /// The offset the port will show for `count` rows (and the footer row
    /// when `has_more`): the stored offset clamped to the table's own
    /// content; `0.0` before the first `Place`.
    fn own_shown_y(&mut self, count: u16, has_more: bool) -> f32 {
        let stored_y = self.scroll.stored_y();
        self.own_max_y(count, has_more)
            .map_or(0.0, |max_y| stored_y.clamp(0.0, max_y))
    }

    /// The insert anchor over the first `count` slots at offset `shown_y`:
    /// the first visible slot, its key and band. Engaged when the offset is
    /// past the top or the pointer is over a row; `None` otherwise, or when
    /// that slot shows no key.
    fn insert_anchor(&mut self, count: u16, shown_y: f32) -> Option<(usize, RowKey, u8)> {
        let book = self.book.get_mut();
        let (row_h, pointer_over) = (book.row_h, book.pointer_slot.is_some());
        if count == 0 || (shown_y <= 0.0 && !pointer_over) {
            return None;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "shown_y >= 0 and clamped to count - 1 <= MAX_SLOTS"
        )]
        let first_vis =
            ((shown_y / row_h).floor().max(0.0) as usize).min(usize::from(count).saturating_sub(1));
        let s = *self.slots[first_vis].current();
        if s.keys[0] != NO_KEY {
            Some((first_vis, s.keys[0], 0_u8))
        } else if s.keys[1] != NO_KEY {
            Some((first_vis, s.keys[1], 1_u8))
        } else {
            None
        }
    }

    /// The largest offset the table's port can show for `count` rows (and
    /// the "+N more" footer row when `has_more`), against the viewport the
    /// port last placed; `None` before the first `Place`.
    fn own_max_y(&mut self, count: u16, has_more: bool) -> Option<f32> {
        let vp_h = self.scroll.viewport_h();
        if !vp_h.is_finite() || vp_h <= 0.0 {
            return None;
        }
        let row_h = self.book.get_mut().row_h;
        let rows = count.saturating_add(u16::from(has_more));
        Some((f32::from(rows) * row_h - vp_h).max(0.0))
    }

    /// The live slot showing `key` in `band` nearest `near`, searching
    /// outward (ties go up). A release build with a duplicated key keeps the
    /// anchor on the copy nearest where it was.
    fn find_key_near(&mut self, count: u16, key: RowKey, band: u8, near: u16) -> Option<u16> {
        let band_idx = usize::from(band);
        if key == NO_KEY || band_idx >= 2 || count == 0 {
            return None;
        }
        let n = usize::from(count);
        let near = usize::from(near).min(n - 1);
        for dist in 0..n {
            let up = near.checked_sub(dist);
            let down = Some(near + dist).filter(|&i| dist > 0 && i < n);
            if up.is_none() && down.is_none() {
                break;
            }
            for idx in [up, down].into_iter().flatten() {
                if self.slots[idx].current().keys[band_idx] == key {
                    #[expect(clippy::cast_possible_truncation, reason = "idx < MAX_SLOTS")]
                    return Some(idx as u16);
                }
            }
        }
        None
    }

    fn find_key_in_band(&mut self, count: u16, key: Option<RowKey>, band: u8) -> Option<u16> {
        let target = key.filter(|&k| k != NO_KEY)?;
        let band_idx = usize::from(band);
        if band_idx >= 2 {
            return None;
        }
        let n = usize::from(count);
        for idx in 0..n {
            if self.slots[idx].current().keys[band_idx] == target {
                #[expect(clippy::cast_possible_truncation, reason = "idx < MAX_SLOTS")]
                return Some(idx as u16);
            }
        }
        None
    }

    fn update_selected_slot(&mut self, marks: &mut Marks, new_slot: Option<u16>, band: u8) {
        let old_slot = self.book.get_mut().selected_slot;
        if let Some(old) = old_slot
            && old_slot != new_slot
        {
            let i = usize::from(old);
            let next_look = self.looks[i].current().with_selected(None);
            self.looks[i].set(marks, next_look);
        }
        if let Some(slot) = new_slot {
            let i = usize::from(slot);
            let next_look = self.looks[i].current().with_selected(Some(band));
            self.looks[i].set(marks, next_look);
            self.sel_rect.set(
                marks,
                SlotRect {
                    slot,
                    band,
                    pressed: false,
                    action: None,
                },
            );
        } else {
            self.sel_rect.set(marks, SlotRect::NONE);
        }
        self.book.get_mut().selected_slot = new_slot;
    }
}

/// Where a table's [`TableState`] and rows live inside the app's window state
/// `S`.
///
/// `Copy` and comparable by lens and `fn` address, so rebuilding a parent view
/// with an equal `Source` skips the table whole.
pub struct Source<S, R> {
    /// Lens into the [`TableState`] field inside `S`.
    pub table: Lens<S, TableState>,
    /// Total getter from `(state, key)` to the row's `Local<R>` cell.
    ///
    /// Must be total: an unknown key returns the app's sentinel row rather
    /// than panicking. Mark the item `#[inline(never)]` so two `Source`s in
    /// different codegen units compare equal by address.
    pub row: fn(&S, RowKey) -> &Local<R>,
}

impl<S, R> Clone for Source<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for Source<S, R> {}

impl<S, R> PartialEq for Source<S, R> {
    fn eq(&self, other: &Self) -> bool {
        self.table == other.table && std::ptr::fn_addr_eq(self.row, other.row)
    }
}

impl<S, R> Eq for Source<S, R> {}

impl<S, R> fmt::Debug for Source<S, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Source")
            .field("table", &self.table)
            .field("row", &(self.row as *const ()))
            .finish()
    }
}

impl<S: State, R> Source<S, R> {
    /// Construct a [`Source`] from a [`TableState`] lens and total row getter.
    #[must_use]
    pub const fn new(table: Lens<S, TableState>, row: fn(&S, RowKey) -> &Local<R>) -> Self {
        Self { table, row }
    }

    /// Address row `key` as a [`LensAt`] that any `of(..)` widget (such as
    /// `Label::of`) takes directly.
    #[must_use]
    pub const fn at(self, key: RowKey) -> LensAt<S, Local<R>> {
        LensAt::new(self.table.state(), self.row, key)
    }

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).select(marks, key, band))`.
    pub fn select(self, lease: &mut Lease<'_>, key: Option<RowKey>, band: u8) -> Shown {
        let mut shown = Shown::No;
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            shown = table.get_mut(s).select(marks, key, band);
        });
        shown
    }
}

/// Crate-private [`ScrollAt`] adapter projecting `TableState.scroll` through a
/// `Lens<S, TableState>`.
pub(crate) struct TableScroll<S>(pub(crate) Lens<S, TableState>);

impl<S> Clone for TableScroll<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for TableScroll<S> {}

impl<S> PartialEq for TableScroll<S> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<S> Eq for TableScroll<S> {}

impl<S: State> ScrollAt for TableScroll<S> {
    type S = S;

    #[inline]
    fn state(self) -> StateId<Self::S> {
        self.0.state()
    }

    #[inline]
    fn get(self, state: &Self::S) -> &ScrollState {
        self.0.get(state).scroll_ref()
    }

    #[inline]
    fn get_mut(self, state: &mut Self::S) -> &mut ScrollState {
        self.0.get_mut(state).scroll_mut()
    }
}

/// Logical y offset of `slot` within `Rows`, shared by placement and reveal
/// math.
#[inline]
#[must_use]
pub(crate) fn row_y(slot: u16, row_h: f32) -> f32 {
    f32::from(slot) * row_h
}

/// Slot `slot`'s span `[y0, y1]` within `Rows`, both ends snapped to whole
/// device pixels at `scale`: slot boxes measured and placed on these spans
/// tile `Rows` with no gap and no overlap whatever `row_h * scale` is (a
/// row height of 20.4 points at 1x gives 20- and 21-pixel slots).
#[inline]
#[must_use]
pub(crate) fn slot_span(slot: u16, row_h: f32, scale: f32) -> [f32; 2] {
    // `slot < MAX_SLOTS`, so `slot + 1` cannot overflow; slot `i`'s bottom
    // and slot `i + 1`'s top are one product, so they snap alike.
    [
        kui_core::layout::snap(row_y(slot, row_h), scale),
        kui_core::layout::snap(row_y(slot.saturating_add(1), row_h), scale),
    ]
}
