//! Table state, data contract types, and writers.

use std::fmt;
use std::ops::{BitOr, BitOrAssign};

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
    const SIDE_MASK: u8 = 0b0000_1100;
    const EDGE_ABOVE: u8 = 0b0001_0000;
    const EDGE_BELOW: u8 = 0b0010_0000;
    const PIVOT_MASK: u8 = Self::SIDE_MASK | Self::EDGE_ABOVE | Self::EDGE_BELOW;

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

    /// Copy of `self` with its pivot side (`0` none, `1` above, `2` below) and
    /// pivot edge bits updated, leaving the selected band untouched.
    #[must_use]
    pub(crate) const fn with_pivot(self, side: u8, edge_above: bool, edge_below: bool) -> Self {
        let mut bits = (side & 0b11) << 2;
        if edge_above {
            bits |= Self::EDGE_ABOVE;
        }
        if edge_below {
            bits |= Self::EDGE_BELOW;
        }
        Self((self.0 & !Self::PIVOT_MASK) | bits)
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

    /// Which side of the pivot line this slot's row sits on.
    #[must_use]
    pub const fn pivot_side(self) -> PivotSide {
        match (self.0 & Self::SIDE_MASK) >> 2 {
            1 => PivotSide::Above,
            2 => PivotSide::Below,
            _ => PivotSide::None,
        }
    }
}

/// Which side of the pivot line a slot's row sits on ([`SlotLook::pivot_side`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PivotSide {
    /// No pivot is set, or the slot shows no live row.
    #[default]
    None,
    /// The row sits above the pivot line.
    Above,
    /// The row sits below the pivot line.
    Below,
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
    /// visible column's (there is no "no column" value). A key activation
    /// (`Enter`, see [`crate::Table::enter`]) has no pointer and reports `0`,
    /// which is also a real column id, so `col` does not tell a key
    /// activation from a click on column 0.
    pub col: u8,
    /// Input stamp of the activating press's pointer-down event (or of the
    /// `Enter` key down) so an app can enforce its own settle window.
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
/// Standalone actions (`group: None`) draw [`kui_widgets::Part::MICRO_KEY`] on
/// the hovered row; contiguous actions sharing `group: Some(g)` draw inside a
/// [`kui_widgets::Part::SEGMENT_GROUP_IN_ROW`] cushion with positioned
/// [`kui_widgets::Part::GROUP_SEGMENT`] keys. Non-hovered rows draw only the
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
    /// Optional contiguous group id for [`kui_widgets::Part::SEGMENT_GROUP_IN_ROW`].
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
    /// inside a [`kui_widgets::Part::SEGMENT_GROUP_IN_ROW`] cushion.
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
    /// Above the slot showing this key. The key must be live when the
    /// pivot is set ([`TableState::set_rows`] first): one no live slot shows
    /// clears the pivot.
    Above(RowKey),
    /// Below the last live slot.
    End,
}

/// Cursor navigation verbs evaluated over the mounted slots and [`Cursor`]
///.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// Previous live slot in the cursor's band.
    Up,
    /// Next live slot in the cursor's band.
    Down,
    /// Move by `delta` live slots in the cursor's band (negative up, positive down).
    By(i16),
    /// Move up by `max(1, viewport_rows - 1)` live slots in the cursor's band.
    PageUp,
    /// Move down by `max(1, viewport_rows - 1)` live slots in the cursor's band.
    PageDown,
    /// First live slot with a key in the cursor's band.
    Home,
    /// Last live slot with a key in the cursor's band.
    End,
    /// Switch to the left band (`0`) on the same slot.
    Left,
    /// Switch to the right band (`1`) on the same slot.
    Right,
}

/// Outcome of [`TableState::nav`] / [`Source::nav`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavOutcome {
    /// Selection moved to the returned cursor (and was revealed).
    Moved(Cursor),
    /// Already at the edge in that direction (or no key on the opposite band).
    Edge,
    /// Cursor names a key not shown in any live slot; cursor left unchanged.
    Lost,
    /// No live slots carry a selectable key.
    Empty,
}

/// Bitset of keyboard navigation keys a focused [`crate::Table`] consumes
///.
///
/// Defaults to [`Self::NONE`]: the table is not focusable, and a click on
/// it focuses nothing (a primary click clears a focused entry field's
/// focus, as one on empty space does). When non-empty, a pointer press of
/// any button on the table takes the focus, and the table takes only the
/// keys enabled here,
/// unmodified, repeats included; everything else returns `Handled::No`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct NavKeys(u8);

impl NavKeys {
    /// No keys: the table is not focusable.
    pub const NONE: Self = Self(0);
    /// `ArrowUp` and `ArrowDown`.
    pub const ARROWS: Self = Self(1 << 0);
    /// `PageUp` and `PageDown`.
    pub const PAGE: Self = Self(1 << 1);
    /// `Home` and `End`.
    pub const HOME_END: Self = Self(1 << 2);
    /// `ArrowLeft` and `ArrowRight` (band switch on a two-band ladder).
    pub const SIDE: Self = Self(1 << 3);

    /// Whether no navigation keys are enabled.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every bit in `other` is set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Union of two key sets (`const`-usable alternative to `|`).
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Raw bitmask representation.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }
}

impl BitOr for NavKeys {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for NavKeys {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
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
    /// Stale link (`Token::MutedDim` plus `Part::ROW_MARK` in `Finish::Warning`).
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
    pub(crate) pivot: Pivot,
    pub(crate) pivot_at: u16,
    pub(crate) pointer_slot: Option<u16>,
    /// The key (and band, `None` for any) of a reveal recorded while the
    /// port had placed no viewport height, which `set_rows` moves with its
    /// key. Only `reveal_slot` records the scroll's pending span, and it
    /// writes this in the same call; this may outlive that span (the port
    /// applied it, or an offset write cancelled it), so `set_rows` acts on
    /// it only while `cancel_pending_reveal` finds the span still pending.
    /// A `select` of a key no slot shows leaves an earlier pending reveal,
    /// as a placed table keeps the offset that reveal already wrote.
    pub(crate) pending_reveal: Option<(RowKey, Option<u8>)>,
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
        // The cursor's band, written by `select`. Nothing reads it yet: the
        // contract keeps it for MT-17's single-band tier, which draws one
        // band of a ladder.
        band: Local<u8>,
        scroll: ScrollState,
        sel_rect: Local<SlotRect>,
        hover_rect: Local<SlotRect>,
        pivot_at_cell: Local<u16>,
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
            pivot_at_cell: cx.local(u16::MAX),
            row_h_cell: cx.local(row_h),
            book: Untracked::new(Book {
                row_h,
                selected_slot: None,
                pivot: Pivot::None,
                pivot_at: u16::MAX,
                pointer_slot: None,
                pending_reveal: None,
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
    /// across the live slots. A release build does not check: the selection,
    /// [`Self::slot_of`] and [`Self::nav`] resolve a duplicated key to its
    /// first slot (a step onto a later copy of the cursor's own key is a
    /// [`NavOutcome::Edge`]), and the insert anchor holds the copy nearest
    /// where it was.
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

        // Re-track the pivot key across `set_rows`: if the pivot key left the
        // live slots, clear the pivot until the app sets one (MT-D3 §3.7, §5).
        let cur_pivot = self.book.get_mut().pivot;
        let (pivot, pivot_at) = self.resolve_pivot(count, cur_pivot);
        self.apply_pivot(marks, old_count, count, pivot, pivot_at);

        // A reveal recorded before the first Place keeps a span; the rows
        // written since may have moved its key. It follows the key, and is
        // dropped with it.
        if let Some((key, band)) = self.book.get_mut().pending_reveal.take()
            && self.scroll.cancel_pending_reveal()
        {
            let slot = match band {
                Some(band) => self.find_key_in_band(count, Some(key), band),
                None => self.find_key_any_band(count, key),
            };
            if let Some(slot) = slot {
                self.reveal_slot(marks, slot, key, band);
            }
        }
    }

    /// Select `(key, band)`, marking only the old and new selected slots'
    /// looks, `cursor`, `band` (when changed), and `sel_rect`, then revealing
    /// the newly selected slot with a 2-row margin. (A pointer selection
    /// does not reveal: its row is already under the pointer, and a reveal
    /// would move another row under it.)
    ///
    /// Returns [`Shown::Yes`] with the slot index if a live slot displays
    /// `key` in `band`, or [`Shown::No`] otherwise (the cursor is still
    /// updated, and no slot is highlighted).
    pub fn select(&mut self, marks: &mut Marks, key: Option<RowKey>, band: u8) -> Shown {
        self.select_at(marks, key, band, true)
    }

    /// [`Self::select`], revealing the selected slot only when `reveal`.
    pub(crate) fn select_at(
        &mut self,
        marks: &mut Marks,
        key: Option<RowKey>,
        band: u8,
        reveal: bool,
    ) -> Shown {
        let normalized = key.filter(|&k| k != NO_KEY);
        self.cursor_cell.set(
            marks,
            Cursor {
                key: normalized,
                band,
            },
        );
        self.band.set(marks, band);
        let count = *self.count_cell.current();
        let new_slot = self.find_key_in_band(count, normalized, band);
        self.update_selected_slot(marks, new_slot, band);
        match new_slot {
            Some(slot) => {
                if reveal && let Some(key) = normalized {
                    self.reveal_slot(marks, slot, key, Some(band));
                }
                Shown::Yes(slot)
            }
            None => Shown::No,
        }
    }

    /// Scroll the live slot currently displaying `key` (in either band) into
    /// view with a 2-row margin without changing the selection.
    pub fn reveal(&mut self, marks: &mut Marks, key: RowKey) -> Shown {
        let count = *self.count_cell.current();
        match self.find_key_any_band(count, key) {
            Some(slot) => {
                self.reveal_slot(marks, slot, key, None);
                Shown::Yes(slot)
            }
            None => Shown::No,
        }
    }

    /// Place or clear the ladder's pivot line, updating `pivot_at` and only
    /// the slots whose pivot side or edge bits changed.
    ///
    /// A [`Pivot::Above`] key must be live: write the rows that show it
    /// ([`Self::set_rows`]) first, since a key no live slot shows clears the
    /// pivot rather than waiting for the key.
    pub fn set_pivot(&mut self, marks: &mut Marks, pivot: Pivot) {
        let count = *self.count_cell.current();
        let (pivot, pivot_at) = self.resolve_pivot(count, pivot);
        self.apply_pivot(marks, count, count, pivot, pivot_at);
    }

    /// Evaluate navigation verb `verb` over the mounted slots and current
    /// [`Cursor`], calling [`Self::select`] on movement.
    pub fn nav(&mut self, marks: &mut Marks, verb: Nav) -> NavOutcome {
        let count = *self.count_cell.current();
        if count == 0 {
            return NavOutcome::Empty;
        }
        let cur = *self.cursor_cell.current();
        let Some(cur_key) = cur.key else {
            return self.nav_select_first_visible(marks, count, cur.band);
        };
        let Some(cur_slot) = self.find_key_in_band(count, Some(cur_key), cur.band) else {
            return NavOutcome::Lost;
        };
        let band = cur.band;
        let band_idx = usize::from(band);
        let n = usize::from(count);
        let cur_idx = usize::from(cur_slot);

        let target: Option<(RowKey, u8)> = match verb {
            Nav::Left => {
                if band == 1 {
                    let key = self.slots[cur_idx].current().keys[0];
                    (key != NO_KEY).then_some((key, 0))
                } else {
                    None
                }
            }
            Nav::Right => {
                if band == 0 {
                    let key = self.slots[cur_idx].current().keys[1];
                    (key != NO_KEY).then_some((key, 1))
                } else {
                    None
                }
            }
            Nav::Home => (0..n)
                .find_map(|i| {
                    let k = self.slots[i].current().keys[band_idx];
                    (k != NO_KEY).then_some((i, k))
                })
                .and_then(|(i, k)| (i != cur_idx).then_some((k, band))),
            Nav::End => (0..n)
                .rev()
                .find_map(|i| {
                    let k = self.slots[i].current().keys[band_idx];
                    (k != NO_KEY).then_some((i, k))
                })
                .and_then(|(i, k)| (i != cur_idx).then_some((k, band))),
            Nav::Up | Nav::Down | Nav::By(_) | Nav::PageUp | Nav::PageDown => {
                let step = match verb {
                    Nav::Up => -1_i32,
                    Nav::Down => 1_i32,
                    Nav::By(delta) => i32::from(delta),
                    Nav::PageUp => -self.page_step(),
                    Nav::PageDown => self.page_step(),
                    _ => unreachable!(),
                };
                self.step_in_band(n, cur_idx, band_idx, step)
                    .map(|k| (k, band))
            }
        };

        let Some((next_key, next_band)) = target else {
            return NavOutcome::Edge;
        };
        // A release build may show a key twice: a step onto a later copy
        // resolves to the first, so the cursor would not move.
        if next_key == cur_key && next_band == band {
            return NavOutcome::Edge;
        }
        let _ = self.select(marks, Some(next_key), next_band);
        NavOutcome::Moved(Cursor {
            key: Some(next_key),
            band: next_band,
        })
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

    /// Edits so far of `slot`'s row cell and look cell, read untracked (for
    /// tests: a writer marks only the cells whose value changed).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn revisions_of(&self, lease: &Lease<'_>, slot: u16) -> Option<(u32, u32)> {
        let i = usize::from(slot);
        Some((
            self.slots.get(i)?.revision(lease),
            self.looks.get(i)?.revision(lease),
        ))
    }

    /// Read the live row count outside the phases.
    #[must_use]
    pub fn count(&self, lease: &Lease<'_>) -> u16 {
        *self.count_cell.get(lease)
    }

    /// Read the current pivot slot index (`0..count` for `Above`, `count` for
    /// `End`, or `u16::MAX` when no pivot is active) outside the phases.
    #[must_use]
    pub fn pivot_at(&self, lease: &Lease<'_>) -> u16 {
        *self.pivot_at_cell.get(lease)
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

    pub(crate) const fn sel_rect_local(&self) -> &Local<SlotRect> {
        &self.sel_rect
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

    /// If the current cursor names a key a live slot displays, return
    /// `Some((key, band, slot))`.
    pub(crate) fn shown_cursor(&mut self) -> Option<(RowKey, u8, u16)> {
        let cur = *self.cursor_cell.current();
        let count = *self.count_cell.current();
        let key = cur.key?;
        let slot = self.find_key_in_band(count, Some(key), cur.band)?;
        Some((key, cur.band, slot))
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
        Some((self.own_content_h(count, has_more) - vp_h).max(0.0))
    }

    /// The height the port will place for `count` rows (and the "+N more"
    /// footer row when `has_more`): on the device grid of the scale the port
    /// last placed at, as Rows' measure commits it, so the table's end is
    /// the port's to the pixel. Unsnapped before the first `Place`. With no
    /// rows, Rows also measures the empty line, which this leaves out: the
    /// end differs only under a viewport shorter than one row.
    fn own_content_h(&mut self, count: u16, has_more: bool) -> f32 {
        let row_h = self.book.get_mut().row_h;
        let raw = f32::from(count.saturating_add(u16::from(has_more))) * row_h;
        let scale = self.scroll.placed_scale();
        // `placed_scale` is 0.0 or finite and positive, so one compare: an
        // `is_finite` test beside it costs each arrow key 19 instructions
        // (F-773).
        if scale > 0.0 {
            kui_core::layout::snap(raw, scale)
        } else {
            raw
        }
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

    fn find_key_any_band(&mut self, count: u16, key: RowKey) -> Option<u16> {
        if key == NO_KEY {
            return None;
        }
        let n = usize::from(count);
        for idx in 0..n {
            let s = *self.slots[idx].current();
            if s.keys[0] == key || s.keys[1] == key {
                #[expect(clippy::cast_possible_truncation, reason = "idx < MAX_SLOTS")]
                return Some(idx as u16);
            }
        }
        None
    }

    fn viewport_rows(&mut self) -> u32 {
        let row_h = self.book.get_mut().row_h;
        let vp_h = self.scroll.viewport_h();
        if !vp_h.is_finite() || vp_h <= 0.0 {
            return 0;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "vp_h > 0 and row_h > 0"
        )]
        {
            (vp_h / row_h).floor().max(0.0) as u32
        }
    }

    fn page_step(&mut self) -> i32 {
        let rows = self.viewport_rows().saturating_sub(1).max(1);
        i32::try_from(rows).unwrap_or(i32::MAX)
    }

    /// Reveal `slot`, which shows `key` (in `band`, or any band for
    /// `None`). Before the first `Place` the scroll keeps the span pending
    /// and the table keeps the key, so a `set_rows` before the first frame
    /// moves the reveal with its row.
    fn reveal_slot(&mut self, marks: &mut Marks, slot: u16, key: RowKey, band: Option<u8>) {
        let row_h = self.book.get_mut().row_h;
        let vp_h = self.scroll.viewport_h();
        let placed = vp_h.is_finite() && vp_h > 0.0;
        self.book.get_mut().pending_reveal = (!placed).then_some((key, band));
        let margin = if placed {
            let vp_rows = self.viewport_rows();
            let margin_rows = (vp_rows.saturating_sub(1) / 2).min(2);
            #[expect(clippy::cast_precision_loss, reason = "margin_rows is 0..=2")]
            {
                (margin_rows as f32) * row_h
            }
        } else {
            // Before the first `ScrollPort::place`, store the 2-row request;
            // `ScrollState::reveal_y` clamps margin once viewport height lands.
            2.0 * row_h
        };
        // Against the rows as written, not as the port last placed them:
        // a `set_rows` earlier in this frame changed them. The content is on
        // the port's device grid, and `reveal_y_within` takes the span's
        // bottom on it, so the last row's reveal stores the port's own end.
        let count = *self.count_cell.current();
        let has_more = *self.has_more_cell.current();
        let content_h = self.own_content_h(count, has_more);
        let top = row_y(slot, row_h);
        self.scroll
            .reveal_y_within(marks, [top, top + row_h], margin, content_h);
    }

    fn nav_select_first_visible(
        &mut self,
        marks: &mut Marks,
        count: u16,
        preferred_band: u8,
    ) -> NavOutcome {
        let row_h = self.book.get_mut().row_h;
        let has_more = *self.has_more_cell.current();
        let shown_y = self.own_shown_y(count, has_more);
        let n = usize::from(count);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "shown_y >= 0 and clamped to n - 1 <= MAX_SLOTS"
        )]
        let first_vis =
            (((shown_y / row_h) - 1e-4).ceil().max(0.0) as usize).min(n.saturating_sub(1));
        let pref = usize::from(preferred_band.min(1));
        let alt = 1 - pref;

        let pick_from = |this: &mut Self, start: usize, end: usize| -> Option<(RowKey, u8)> {
            for i in start..end {
                let keys = this.slots[i].current().keys;
                if keys[pref] != NO_KEY {
                    #[expect(clippy::cast_possible_truncation, reason = "pref is 0 or 1")]
                    return Some((keys[pref], pref as u8));
                }
                if keys[alt] != NO_KEY {
                    #[expect(clippy::cast_possible_truncation, reason = "alt is 0 or 1")]
                    return Some((keys[alt], alt as u8));
                }
            }
            None
        };

        let found = pick_from(self, first_vis, n).or_else(|| pick_from(self, 0, first_vis));
        let Some((key, band)) = found else {
            return NavOutcome::Empty;
        };
        let _ = self.select(marks, Some(key), band);
        NavOutcome::Moved(Cursor {
            key: Some(key),
            band,
        })
    }

    fn step_in_band(
        &mut self,
        count: usize,
        cur_idx: usize,
        band_idx: usize,
        step: i32,
    ) -> Option<RowKey> {
        if step == 0 || band_idx >= 2 {
            return None;
        }
        let mut remaining = step.unsigned_abs();
        let mut last_valid: Option<RowKey> = None;
        if step > 0 {
            for i in (cur_idx + 1)..count {
                let k = self.slots[i].current().keys[band_idx];
                if k != NO_KEY {
                    last_valid = Some(k);
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
        } else {
            for i in (0..cur_idx).rev() {
                let k = self.slots[i].current().keys[band_idx];
                if k != NO_KEY {
                    last_valid = Some(k);
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
        }
        last_valid
    }

    /// `pivot` over the first `count` live slots: the pivot to store (an
    /// `Above` whose key no live slot shows is cleared) and its slot index
    /// (`u16::MAX` for none). One key scan.
    fn resolve_pivot(&mut self, count: u16, pivot: Pivot) -> (Pivot, u16) {
        let at = match pivot {
            Pivot::None => u16::MAX,
            Pivot::Above(key) => self.find_key_any_band(count, key).unwrap_or(u16::MAX),
            Pivot::End => {
                if count > 0 {
                    count
                } else {
                    u16::MAX
                }
            }
        };
        match pivot {
            Pivot::Above(_) if at == u16::MAX => (Pivot::None, u16::MAX),
            other => (other, at),
        }
    }

    /// Store the resolved `pivot` at `new_pivot_at` and rewrite only the
    /// looks whose pivot bits can change.
    fn apply_pivot(
        &mut self,
        marks: &mut Marks,
        old_count: u16,
        count: u16,
        pivot: Pivot,
        new_pivot_at: u16,
    ) {
        let old_pivot_at = self.book.get_mut().pivot_at;
        self.book.get_mut().pivot = pivot;
        self.book.get_mut().pivot_at = new_pivot_at;
        self.pivot_at_cell.set(marks, new_pivot_at);

        // No pivot before or after: every look's pivot bits are already 0.
        let max_touch = usize::from(old_count.max(count));
        if max_touch == 0 || (old_pivot_at == u16::MAX && new_pivot_at == u16::MAX) {
            return;
        }

        // Determine the minimal index span whose pivot look bits can differ:
        // when both old and new pivots are active at the same count, only
        // slots between old_pivot_at and new_pivot_at (inclusive of edge_below)
        // can change (MT-D3 §3.3, §3.5: |b - a| + 1 slots on a pivot jump).
        let (lo, hi) = if old_count == count && old_pivot_at != u16::MAX && new_pivot_at != u16::MAX
        {
            let a = usize::from(old_pivot_at);
            let b = usize::from(new_pivot_at);
            let start = a.min(b).saturating_sub(1);
            let end = a.max(b).min(max_touch - 1);
            (start, end)
        } else {
            (0, max_touch - 1)
        };

        let n = usize::from(count);
        for i in lo..=hi {
            let (side, edge_above, edge_below) = if i >= n || new_pivot_at == u16::MAX {
                (0_u8, false, false)
            } else {
                let p = usize::from(new_pivot_at);
                if p == n {
                    (1_u8, false, i + 1 == n)
                } else if i < p {
                    (1_u8, false, false)
                } else {
                    (2_u8, i == p, false)
                }
            };
            let next_look = self.looks[i]
                .current()
                .with_pivot(side, edge_above, edge_below);
            self.looks[i].set(marks, next_look);
        }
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

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).nav(marks, verb))`.
    pub fn nav(self, lease: &mut Lease<'_>, verb: Nav) -> NavOutcome {
        let mut outcome = NavOutcome::Empty;
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            outcome = table.get_mut(s).nav(marks, verb);
        });
        outcome
    }

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).reveal(marks, key))`.
    pub fn reveal(self, lease: &mut Lease<'_>, key: RowKey) -> Shown {
        let mut shown = Shown::No;
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            shown = table.get_mut(s).reveal(marks, key);
        });
        shown
    }

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).set_pivot(marks, pivot))`.
    pub fn set_pivot(self, lease: &mut Lease<'_>, pivot: Pivot) {
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            table.get_mut(s).set_pivot(marks, pivot);
        });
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
    type Model = ScrollState;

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
