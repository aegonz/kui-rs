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
use std::ops::Range;

use kui_core::layout::Axis;
use kui_widgets::list::{ListPos, ListState, MIN_PITCH, Window};
use kui_widgets::{Finish, InlineText, Placed, ScrollAt, ScrollAxes, ScrollModel, Tone};

use kui_data::{MAX_TOTALS, PubMsg, Publication, SortSpec};

use crate::fed::FedSource;
use crate::panes::HScroll;
use crate::select::{KeySet, Selection};
use crate::tracks::COL_IDS;

/// The app's id for a row: a record, a list entry, an inventory item.
///
/// Shares the `u32` domain of [`LensAt`] so [`Source::at`] names any single row
/// directly for `Label::of` or other cell readers.
pub type RowKey = u32;

/// Sentinel indicating no row: an unused slot or the missing side of a rung.
pub const NO_KEY: RowKey = u32::MAX;

/// Maximum mounted slot count accepted by [`TableState::new`].
///
/// It bounds the pool of slot nodes the table's rows are realized into. The
/// rows themselves have no cap ([`TableState::set_rows`] keeps every row);
/// the pool needs only to cover the viewport and its overscan.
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
    /// Text by id, resolved in Paint through the table's
    /// [`Table::texts`](crate::Table::texts) (`|state, id| ..`) and
    /// ellipsized at the column track's edge, as [`Self::Text`]: a slot
    /// holds the id, not the string, so a long name costs the row 4 bytes.
    /// A string the window has not shaped before shapes, and allocates, in
    /// the Paint that first draws it (design 1.5 §3.9). The text is read
    /// untracked: it must not change under its id while a row shows it.
    Ref(u32, Tone),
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
    /// The selection's: the position its slot shows, kept by every realize
    /// ([`FREE`] for none, and on the hover, whose Paint reads the layout),
    /// so its Paint reads no layout.
    pub(crate) pos: u32,
}

impl SlotRect {
    pub(crate) const NONE: Self = Self {
        slot: u16::MAX,
        band: 0,
        pressed: false,
        action: None,
        pos: FREE,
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

/// Argument delivered to [`crate::Table::on_resize`] when a resize drag on
/// the head ends with a column at a width other than the one it began with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resized {
    /// The column's [`Col::id`].
    pub col: u8,
    /// The width the drag gave it, in points. A drag always reports
    /// `Some`; the `Option` matches [`TableState::column_width`], where
    /// `None` is the column's own ([`Col::chars`]).
    pub width: Option<u16>,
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
    /// Whether it is an action, not `()`: the table only takes the input
    /// that fires one when it is (the head takes no click without
    /// [`crate::Table::on_sort`]).
    #[doc(hidden)]
    const SET: bool;

    /// Fire this action through `lease` with `arg` (no-op for `()`).
    fn fire(self, lease: &mut Lease<'_>, arg: Arg);
}

impl sealed::Sealed for () {}
impl<Arg> TableAction<Arg> for () {
    const SET: bool = false;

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
    const SET: bool = true;

    #[inline]
    fn fire(self, lease: &mut Lease<'_>, arg: Arg) {
        lease.fire(&self, arg);
    }
}

/// What a [`TableState::set_rows_as`] changed, as its caller knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowsChange {
    /// Rows that stayed may have changed their relative order (a re-sort):
    /// the scroll position is kept, so the same positions stay in view.
    Reordered,
    /// Only inserts and removes: an anchored view (scrolled down, or the
    /// pointer over the rows) keeps its rows where they are on screen.
    Shifted,
    /// Another filter, a search typed on or cleared. The view goes by the
    /// first of these that holds, wherever the pointer is:
    ///
    /// | Before | After |
    /// |---|---|
    /// | **Selected:** the cursor's row, still among the rows, was in view, or the old filter hid it | That row: at its place on screen, as far as the rows around it reach; or brought into view |
    /// | **Scrolled** down | The first row in view that stayed, at its place on screen; with none, the cursor's row if it is among the rows, else the top |
    /// | **Neither** | The top |
    ///
    /// So a row found by a search is still there once the search is cleared.
    /// (Told as a shift, a scrolled view would be left at the end of fewer
    /// rows.) A fed table does the same when its worker's query changes.
    Filtered,
}

/// How far from a row that left a fed table's order the rows beside it are
/// looked for, either way: past it, no row is near.
const BESIDE_REACH: usize = 1_024;

/// Where the cursor's row stood when the rows left it out: between two rows
/// that stayed, each the nearest one on its side as each new order found it.
/// Rows that come back between them later are not known to be nearer: the
/// order does not say on which side of a hidden row they are.
#[derive(Clone, Copy, Debug)]
struct Gone {
    /// The cursor's key it tells of.
    cursor: RowKey,
    above: Option<RowKey>,
    below: Option<RowKey>,
}

/// The place of `cursor`, which `now` leaves out, between two rows that `now`
/// holds. `gone` is its place so far, if it was out of `was` too: each of the
/// two stands while its row stays, and moves on, away from the cursor's, once
/// it leaves.
#[cold]
fn beside(
    was: &Publication,
    now: &Publication,
    cursor: RowKey,
    gone: Option<Gone>,
) -> Option<Gone> {
    let (above, below) = match was.pos_of(cursor) {
        Some(at) => (Some(at), Some(at)),
        None => {
            let gone = gone.filter(|gone| gone.cursor == cursor)?;
            let at = |key: Option<RowKey>| was.pos_of(key?);
            (at(gone.above), at(gone.below))
        }
    };
    let order = was.order();
    let stays = |&key: &RowKey| now.pos_of(key).is_some();
    let reach = BESIDE_REACH + 1;
    let above = above.and_then(|at| {
        let up = order[..=at as usize].iter().rev();
        up.take(reach).copied().find(stays)
    });
    let below = below.and_then(|at| {
        let down = order[at as usize..].iter();
        down.take(reach).copied().find(stays)
    });
    (above.is_some() || below.is_some()).then_some(Gone {
        cursor,
        above,
        below,
    })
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
    /// Above the row of this key. The key must be among the rows when the
    /// pivot is set ([`TableState::set_rows`] first): one not among them
    /// clears the pivot.
    Above(RowKey),
    /// Below the last row.
    End,
}

/// Cursor navigation verbs evaluated over the rows, in their order, and the
/// [`Cursor`]. With no cursor, each selects the first row on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// Previous row with a key in the cursor's band.
    Up,
    /// Next row with a key in the cursor's band.
    Down,
    /// Move by `delta` rows in the cursor's band (negative up, positive
    /// down). `0` moves nothing and leaves a multi-select table's set as it
    /// is.
    By(i16),
    /// Move up by `max(1, viewport_rows - 1)` rows in the cursor's band.
    PageUp,
    /// Move down by `max(1, viewport_rows - 1)` rows in the cursor's band.
    PageDown,
    /// First row with a key in the cursor's band.
    Home,
    /// Last row with a key in the cursor's band.
    End,
    /// Switch to the left band (`0`) on the same row.
    Left,
    /// Switch to the right band (`1`) on the same row.
    Right,
}

impl Nav {
    /// Whether it moves the cursor up or down the rows (not across a
    /// ladder's bands): the moves Shift extends a multi-select table's
    /// range with. A move by no rows is none.
    pub(crate) const fn is_vertical(self) -> bool {
        match self {
            Self::By(delta) => delta != 0,
            Self::Up | Self::Down | Self::PageUp | Self::PageDown | Self::Home | Self::End => true,
            Self::Left | Self::Right => false,
        }
    }
}

/// Outcome of [`TableState::nav`] / [`Source::nav`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavOutcome {
    /// Selection moved to the returned cursor (and was revealed).
    Moved(Cursor),
    /// Already at the edge in that direction (or no key on the opposite band).
    Edge,
    /// Cursor names a key not among the rows; cursor left unchanged.
    Lost,
    /// No row carries a selectable key.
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
/// unmodified, repeats included; everything else returns `Handled::No`. A
/// multi-select table ([`TableState::multi_select`]) also takes Shift with
/// an enabled up or down key, and Command-A.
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
    /// App-defined column id, unique within a table's columns: it names
    /// the column to [`CellFn`] and [`TotalsFn`], in [`RowHit::col`], in
    /// the sort ([`SortSpec::col`]) and for its width
    /// ([`TableState::column_width`]). A width is kept by id while the
    /// table's state lives, so a column given an id another column had (a
    /// retired one, say) takes that column's saved width. A debug build
    /// stops in [`crate::Table::new`] when two columns share an id.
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

/// The texts [`Cell::Ref`] names: `(state, id)` to the string.
///
/// It gives `""` for an id it does not know. Read untracked in Paint: the
/// text behind an id must not change while a row shows it; a new text takes
/// a new id ([`crate::Table::texts`]).
pub type TextsFn<S> = fn(&S, u32) -> &str;

/// Pure cell formatter over a copied row value.
pub type CellFn<R> = fn(&R, col: u8) -> Cell;

/// The cell a column of the totals row shows, from the sums and the
/// column's [`Col::id`].
///
/// The sums are exact, in minor units, as [`TableState::totals`] gives
/// them. [`Cell::Num`] with [`Num::wide`] and the column's scale shows a
/// sum exactly.
pub type TotalsFn = fn(&[i128; MAX_TOTALS], col: u8) -> Cell;

/// A totals row pinned under a table's rows ([`crate::Table::totals`]):
/// `label` in the first column shown, and `cell`'s cell in each of the
/// others.
#[derive(Clone, Copy)]
pub struct Totals {
    /// What the first column shows (`"Total"`, `"Filtered sum"`).
    pub label: &'static str,
    /// The cell each other column shows; never called for the first.
    pub cell: TotalsFn,
}

impl Totals {
    /// A totals row with `label` in its first column and `cell`'s cells in
    /// the others.
    #[must_use]
    pub const fn new(label: &'static str, cell: TotalsFn) -> Self {
        Self { label, cell }
    }
}

impl PartialEq for Totals {
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label && std::ptr::fn_addr_eq(self.cell, other.cell)
    }
}

impl fmt::Debug for Totals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Totals")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// Event-rate ink classifier reading only event-rate cells (link state,
/// generations) through `rd`.
pub type InkFn<S, R> = fn(&Rd<'_, lane::Paint>, &S, &R) -> RowInk;

/// The window a table realizes once its rows outgrow the pool (design 1.5
/// §3.2): steps of 2 rows and 2 rows of overscan. A re-keyed slot is cheap,
/// and every overscan row costs a Paint on a jump.
pub const TABLE_WINDOW: Window = Window {
    step: 2,
    overscan: 2,
};

/// A slot's position while it shows no row.
pub(crate) const FREE: u32 = u32::MAX;

/// An empty key-to-slot entry.
const NO_ENTRY: (u64, u16) = (u64::MAX, u16::MAX);

/// A reveal recorded before the port placed a viewport: the key (and band,
/// `None` for any), and the position it was asked from. It follows its key
/// through `set_rows` and is resolved once the viewport is known, from
/// `from`, so the first frame shows the row as a placed table would have.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PendingReveal {
    key: RowKey,
    band: Option<u8>,
    from: ListPos,
}

/// The rows' order: positions to rows.
pub(crate) enum Order {
    /// An app-ordered table's: every row the app passed
    /// ([`TableState::set_rows`]), in its order. Grown only past its
    /// high-water mark.
    Keyed(Vec<Slot>),
    /// A fed table's: the data worker's publication last applied
    /// ([`crate::FedSource::apply`]), one band-0 key a position and its
    /// inverse.
    Fed(Box<Publication>),
}

/// The keys of an order's rows (band 0), in its order.
fn order_keys(order: &Order) -> impl Iterator<Item = RowKey> + Clone + '_ {
    #[expect(clippy::cast_possible_truncation, reason = "positions fit u32")]
    let len = order.len() as u32;
    (0..len).map(move |p| order.at(p).keys[0])
}

/// The keys (band 0) at the positions from `anchor`'s to `key`'s, both
/// in: `None` when either is not in the order.
fn range_of(
    order: &Order,
    anchor: RowKey,
    key: RowKey,
) -> Option<impl Iterator<Item = RowKey> + Clone + '_> {
    if anchor == NO_KEY {
        return None;
    }
    let a = order.find(anchor, Some(0))?;
    let b = order.find(key, Some(0))?;
    Some((a.min(b)..=a.max(b)).map(move |p| order.at(p).keys[0]))
}

/// Whether the view an anchor tells of was scrolled down from the top.
fn scrolled(&(top, within): &(u32, f32)) -> bool {
    top > 0 || within > 0.0
}

/// A click's or a key's change to a multi-select table's set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gesture {
    /// The row alone (a click, an arrow): it becomes the anchor.
    Only,
    /// The row in or out (Command-click): it becomes the anchor.
    Toggle,
    /// The rows from the anchor to the row (Shift-click, Shift and an
    /// arrow), replacing the set or, with `add` (Command too), joining it.
    Range { add: bool },
    /// Every row the order holds (Command-A).
    All,
}

impl fmt::Debug for Order {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keyed(rows) => f.debug_tuple("Keyed").field(&rows.len()).finish(),
            Self::Fed(publication) => f.debug_tuple("Fed").field(publication).finish(),
        }
    }
}

impl Order {
    /// How many rows the order holds.
    fn len(&self) -> usize {
        match self {
            Self::Keyed(rows) => rows.len(),
            Self::Fed(publication) => publication.order().len(),
        }
    }

    /// The row at position `p` (below [`Self::len`]).
    #[inline]
    fn at(&self, p: u32) -> Slot {
        match self {
            Self::Keyed(rows) => rows[p as usize],
            Self::Fed(publication) => Slot::row(publication.order()[p as usize]),
        }
    }

    /// The position of `key` in `band` (`None`: either band): a scan of a
    /// keyed order (a key press's cost, never a frame's), the inverse of a
    /// fed one (whose rows are band 0's).
    fn find(&self, key: RowKey, band: Option<u8>) -> Option<u32> {
        match self {
            Self::Keyed(rows) => rows
                .iter()
                .position(|s| match band {
                    Some(b) => s.keys.get(usize::from(b)) == Some(&key),
                    None => s.keys.contains(&key),
                })
                .and_then(|p| u32::try_from(p).ok()),
            Self::Fed(publication) => match band {
                None | Some(0) => publication.pos_of(key),
                Some(_) => None,
            },
        }
    }

    /// The key `step` rows that show a key in band `b` away from position
    /// `from`, or the last one there is on the way.
    fn step(&self, from: u32, b: usize, step: i32) -> Option<RowKey> {
        match self {
            Self::Keyed(rows) => step_in(rows, from, b, step),
            Self::Fed(publication) => {
                let order = publication.order();
                if step == 0 || b != 0 || order.is_empty() {
                    return None;
                }
                let last = order.len() - 1;
                let to = if step > 0 {
                    (from as usize)
                        .saturating_add(step.unsigned_abs() as usize)
                        .min(last)
                } else {
                    (from as usize).saturating_sub(step.unsigned_abs() as usize)
                };
                (to != from as usize).then(|| order[to])
            }
        }
    }

    /// The first (`last`: the last) position that shows a key in band `b`.
    fn end(&self, b: usize, last: bool) -> Option<u32> {
        let count = u32::try_from(self.len()).unwrap_or(u32::MAX);
        if count == 0 {
            return None;
        }
        match self {
            Self::Keyed(rows) => {
                let shows = |p: &u32| rows[*p as usize].keys[b] != NO_KEY;
                if last {
                    (0..count).rev().find(shows)
                } else {
                    (0..count).find(shows)
                }
            }
            Self::Fed(_) if b != 0 => None,
            Self::Fed(_) => Some(if last { count - 1 } else { 0 }),
        }
    }
}

/// Untracked bookkeeping inside [`TableState`]: what only the writers read.
#[derive(Debug)]
pub(crate) struct Book {
    pub(crate) selected_slot: Option<u16>,
    pub(crate) pivot: Pivot,
    /// The pivot's position (`count` for [`Pivot::End`], [`FREE`] for none).
    pub(crate) pivot_at: u32,
    pub(crate) pointer_slot: Option<u16>,
    pub(crate) pending_reveal: Option<PendingReveal>,
    /// The rows, in their order.
    order: Order,
    /// A fed table's slots re-keyed by a realize and not settled yet:
    /// `(slot, key)`, `NO_KEY` for none (capacity: the pool). The settle
    /// blanks each slot's row cell, then gives the pairs to the row table,
    /// which fills the cells: a slot never shows its old key's row.
    pub(crate) rekeyed: Vec<(u32, u32)>,
    /// Each slot's place in `rekeyed`, [`FREE`] if none: a slot re-keyed
    /// twice before a settle is named once, for its last key.
    pub(crate) rekey_at: Box<[u32]>,
    /// A fed table's key each slot shows in the row table (`NO_KEY` for
    /// none): a placed slot's row, or the watched cursor row's.
    shown: Box<[RowKey]>,
    /// The slot that keeps a fed table's cursor row while it is out of the
    /// window, `u16::MAX` for none: unplaced and unpainted, its cell stays
    /// current (design 1.5 §3.6.1, watched rows).
    watch: u16,
    /// The cell the fed source keeps the cursor's row in
    /// ([`crate::FedSource::with_cursor_cell`]), `u32::MAX` for none;
    /// whether the cursor or its slot may have moved since the last
    /// settle (every follow sets it, with no test, and it counts only while
    /// a cell is bound); and the slot and key the last settle saw the
    /// cursor's row in
    /// (`u32::MAX` and `NO_KEY` for none): a drain into that slot is the
    /// cursor's row.
    mirror_at: u32,
    mirror_owed: bool,
    mirror: (u32, RowKey),
    /// The key a fed table's last reveal showed, until a scroll, a
    /// selection or an apply after its frame: a publication applied for the
    /// same frame reveals it at its new position.
    revealed: Option<(RowKey, Option<u8>)>,
    /// Where the cursor's row stood, once the rows left it out: what an
    /// arrow moves from ([`TableState::nav_beside`]). It counts only while
    /// the cursor is the key it names, so a cursor that moves clears nothing;
    /// a fed table's next publication does.
    gone: Option<Gone>,
    /// Every key a live slot shows (both bands), and a keyless rung's
    /// position, to its slot: open addressing, a power of two at least
    /// four times the pool, rebuilt by each realize that changes a slot.
    map: Box<[(u64, u16)]>,
    /// Realize's scratch: each slot's next position, whether it keeps its
    /// row, and the positions that enter.
    next: Box<[u32]>,
    kept: Box<[bool]>,
    enter: Vec<u32>,
    /// An anchored `set_rows`' scratch: each slot's row's new position, and
    /// the slots by their old position.
    moved: Box<[u32]>,
    by_old: Box<[u16]>,
    /// The rows last realized, and whether the order changed since.
    realized: Range<u32>,
    stale: bool,
    #[cfg(debug_assertions)]
    seen: Vec<RowKey>,
}

impl Book {
    /// A fed table's row table follows the slots just realized (nothing for
    /// an app-ordered table): each slot whose key changed is re-keyed at
    /// the next settle, and the cursor's row, out of the window `range`, is
    /// watched in a spare slot (the one it had, if it is still spare).
    fn follow_fed(&mut self, cursor: Cursor, range: &Range<u32>) {
        let Order::Fed(publication) = &self.order else {
            return;
        };
        let watched = watched_key(publication, cursor, range);
        self.watch = watch_slot(&self.next, &self.shown, self.watch, watched);
        self.mirror_owed = true;
        let order = publication.order();
        for s in 0..self.shown.len() {
            let want = wants(&self.next, order, self.watch, s, watched);
            if self.shown[s] != want {
                self.shown[s] = want;
                rekey(&mut self.rekeyed, &mut self.rekey_at, s, want);
            }
        }
    }

    /// [`Self::follow_fed`] after a move of the cursor alone, the book not
    /// stale: every slot shows what the last walk gave it, and only the
    /// watch can move, so only the slot it leaves and the one it takes are
    /// followed, in the walk's order. One lookup when the cursor's row is in
    /// the window and was before.
    fn follow_watch(&mut self, cursor: Cursor, range: &Range<u32>) {
        debug_assert!(!self.stale, "a stale book follows in full");
        let Order::Fed(publication) = &self.order else {
            return;
        };
        let watched = watched_key(publication, cursor, range);
        self.mirror_owed = true;
        let old = self.watch;
        if old == u16::MAX && watched.is_none() {
            return;
        }
        let watch = watch_slot(&self.next, &self.shown, old, watched);
        self.watch = watch;
        let order = publication.order();
        let mut follow = |s: u16| {
            let s = usize::from(s);
            let want = wants(&self.next, order, watch, s, watched);
            if self.shown[s] != want {
                self.shown[s] = want;
                rekey(&mut self.rekeyed, &mut self.rekey_at, s, want);
            }
        };
        let (low, high) = (old.min(watch), old.max(watch));
        if low != u16::MAX {
            follow(low);
        }
        if high != u16::MAX && high != low {
            follow(high);
        }
        #[cfg(debug_assertions)]
        for s in 0..self.shown.len() {
            debug_assert_eq!(
                self.shown[s],
                wants(&self.next, order, watch, s, watched),
                "slot {s} is not where the walk would leave it"
            );
        }
    }
}

/// A fed table's cursor key when its row is out of the window `range`
/// (none when it is in it, or there is no cursor).
fn watched_key(publication: &Publication, cursor: Cursor, range: &Range<u32>) -> Option<RowKey> {
    cursor
        .key
        .filter(|&k| cursor.band == 0 && publication.pos_of(k).is_some_and(|p| !range.contains(&p)))
}

/// The slot that watches `watched`: `old`, the one that does now, if it is
/// still spare, else the highest spare one; `u16::MAX` for none.
fn watch_slot(next: &[u32], shown: &[RowKey], old: u16, watched: Option<RowKey>) -> u16 {
    match watched {
        Some(k)
            if old != u16::MAX
                && next[usize::from(old)] == FREE
                && shown[usize::from(old)] == k =>
        {
            old
        }
        // The highest free slot: entering rows take the lowest first.
        Some(_) => next
            .iter()
            .rposition(|&p| p == FREE)
            .and_then(|s| u16::try_from(s).ok())
            .unwrap_or(u16::MAX),
        None => u16::MAX,
    }
}

/// The key slot `s` shows once followed: a placed slot's row, the watched
/// row in the `watch` slot, else none.
#[inline]
fn wants(next: &[u32], order: &[RowKey], watch: u16, s: usize, watched: Option<RowKey>) -> RowKey {
    let p = next[s];
    if p != FREE {
        order[p as usize]
    } else if s == usize::from(watch) {
        watched.unwrap_or(NO_KEY)
    } else {
        NO_KEY
    }
}

/// Name slot `s` for `key` in a fed table's re-keyed list, once.
fn rekey(rekeyed: &mut Vec<(u32, u32)>, at: &mut [u32], s: usize, key: RowKey) {
    #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
    let slot = s as u32;
    match at[s] {
        FREE => {
            #[expect(clippy::cast_possible_truncation, reason = "at most one entry a slot")]
            let i = rekeyed.len() as u32;
            at[s] = i;
            rekeyed.push((slot, key));
        }
        i => rekeyed[i as usize].1 = key,
    }
}

/// The identity a row keeps its slot by: its band-0 key, else its band-1
/// key, else (a rung with neither) its position.
fn ident(slot: &Slot, pos: u32) -> u64 {
    if slot.keys[0] != NO_KEY {
        u64::from(slot.keys[0])
    } else if slot.keys[1] != NO_KEY {
        u64::from(slot.keys[1])
    } else {
        (1 << 32) | u64::from(pos)
    }
}

/// `key`'s home in a power-of-two table of `len` entries.
const fn home(key: u64, len: usize) -> usize {
    // Fibonacci hashing: the high half of the product.
    ((key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize) & (len - 1)
}

/// The slot `map` gives `key`.
fn map_slot(map: &[(u64, u16)], key: u64) -> Option<u16> {
    let mask = map.len() - 1;
    let mut i = home(key, map.len());
    loop {
        let (k, s) = map[i];
        if k == key {
            return Some(s);
        }
        if k == u64::MAX {
            return None;
        }
        i = (i + 1) & mask;
    }
}

/// Map `key` to `slot`; a key already there keeps its first slot.
fn map_insert(map: &mut [(u64, u16)], key: u64, slot: u16) {
    let mask = map.len() - 1;
    let mut i = home(key, map.len());
    loop {
        let k = map[i].0;
        if k == u64::MAX {
            map[i] = (key, slot);
            return;
        }
        if k == key {
            return;
        }
        i = (i + 1) & mask;
    }
}

/// The key `step` rows that show a key in band `b` away from position
/// `from` in `order`, or the last one there is on the way.
fn step_in(order: &[Slot], from: u32, b: usize, step: i32) -> Option<RowKey> {
    if step == 0 {
        return None;
    }
    let mut remaining = step.unsigned_abs();
    let mut last = None;
    let from = from as usize;
    let mut visit = |k: RowKey| {
        if k != NO_KEY {
            last = Some(k);
            remaining -= 1;
        }
        remaining == 0
    };
    if step > 0 {
        for slot in order.iter().skip(from + 1) {
            if visit(slot.keys[b]) {
                break;
            }
        }
    } else {
        for slot in order[..from].iter().rev() {
            if visit(slot.keys[b]) {
                break;
            }
        }
    }
    last
}

/// The pivot bits of the row at `pos` with the pivot at `at` among `count`
/// rows: its side, and whether the line is drawn above or below it.
const fn pivot_bits(pos: u32, at: u32, count: u32) -> (u8, bool, bool) {
    if pos == FREE || at == FREE {
        (0, false, false)
    } else if at == count {
        (1, false, pos + 1 == count)
    } else if pos < at {
        (1, false, false)
    } else {
        (2, pos == at, false)
    }
}

kui_core::state! {
    /// A table's own cells, nested inside the state the app's ingest applies
    /// own so applies, reducers, and handlers call the same writers.
    ///
    /// The rows live whole in the state, in the app's order; a pool of slot
    /// rows shows them. A key keeps its slot while its row stays realized,
    /// so a shift of every position (an insert above, a re-sort) moves
    /// slots and repaints only the rows that enter (design 1.5 §3.5).
    ///
    /// One state backs one mounted table: a second table mounted over it
    /// would share its scroll, its sideways offset and a column drag's
    /// hold, and a fresh mount clears a hold the other one still owns, and,
    /// if it comes out whole, what the other one's panes scroll over.
    pub struct TableState {
        slots: Box<[Local<Slot>]>,
        looks: Box<[Local<SlotLook>]>,
        // Each slot's position, `FREE` while it shows no row: Rows' Place
        // and Paint, and the selection and hover read it.
        layout: Local<Box<[u32]>>,
        // Whether each slot shows a row: Rows' Measure reads it, so a shift
        // or a step, which moves rows between live slots, measures nothing.
        live: Local<Box<[bool]>>,
        // Whether the rows outnumber the pool: Rows' Build reads it (not
        // the count, which every append changes) to realize at its
        // boundary for a viewport that grew.
        past_pool: Local<bool>,
        cursor_cell: Local<Cursor>,
        // A multi-select table's selected keys and its range anchor
        // (`Self::multi_select`); none on a single-select one. Rows' Paint
        // and the selection node read it, so a selection change repaints
        // those two and never a slot.
        picks: Local<KeySet>,
        // Whether the table selects many rows: written once, by
        // `Self::multi_select`, and never edited. The table's Build reads it
        // into Rows' and the selection node's props, so a single-select
        // table's Paint reads no set, and its writers test this flag alone.
        multi: Local<bool>,
        // The cursor's band, written by `select`. Nothing reads it yet: the
        // contract keeps it for MT-17's single-band tier, which draws one
        // band of a ladder.
        band: Local<u8>,
        list: ListState,
        sel_rect: Local<SlotRect>,
        hover_rect: Local<SlotRect>,
        row_h_cell: Local<f32>,
        // Bumped when a writer outside the table re-keyed a fed table's
        // slots: Rows' Build reads it and settles them at its boundary.
        owed: Local<u32>,
        // Bumped by each reveal of a fed table, and read by nothing: a
        // publication applied while its mark waits joins the reveal's frame.
        // A reveal of a row in view bumps it too, so it asks one frame that
        // runs nothing: the mark is what bounds the reveal to its frame.
        revealed_at: Local<u32>,
        // The order the rows on glass are in: a fed table's newest
        // publication's, or what the app wrote. The head draws its mark
        // from it.
        sort_cell: Local<SortSpec>,
        // Each column's width in points by its `Col::id`, `0` for its own
        // (`Col::chars`): the head's resize drag and the app write it, and
        // every Measure that lays out the columns reads it, one entry a
        // column, through the id it already holds. Kept while the state
        // lives, whatever columns the table shows.
        widths: Local<[u16; COL_IDS]>,
        // The sums the totals row shows: a fed table's newest
        // publication's, or what the app wrote. Only the totals row's
        // Paint reads it.
        totals_cell: Local<[i128; MAX_TOTALS]>,
        // A table that pins its first column: where its other columns are
        // scrolled sideways. Only the three panes' ports read it, in Props.
        hscroll: HScroll,
        // Whether a resize drag holds the head: a split table stays split
        // until the drag ends. Only a split table's Measure reads it.
        dragging: Local<bool>,
        book: Untracked<Book>,
    }
}

/// Write `next` into the totals cell, marking it only when a sum changed;
/// returns whether one did.
fn write_totals(
    cell: &mut Local<[i128; MAX_TOTALS]>,
    marks: &mut Marks,
    next: &[i128; MAX_TOTALS],
) -> bool {
    cell.edit_if(marks, |sums| {
        let changed = sums != next;
        *sums = *next;
        (changed, changed)
    })
}

impl TableState {
    /// A table with a pool of `slots` slot rows (at most [`MAX_SLOTS`],
    /// `1,024`) of `row_h` logical points each.
    ///
    /// Every row the app passes is reachable; the pool bounds how many are
    /// realized at once. While the rows fit the pool every one is realized;
    /// past it, the rows in view and [`TABLE_WINDOW`]'s overscan are. Size
    /// the pool for the tallest viewport the table gets plus its overscan:
    /// every slot is a node that repaints on its own row's ticks, in view
    /// or not.
    ///
    /// # Panics
    ///
    /// Panics if `slots > MAX_SLOTS` or `row_h` is not finite and at least
    /// one point.
    #[must_use]
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>, slots: u16, row_h: f32) -> Self {
        assert!(
            slots <= MAX_SLOTS,
            "TableState::new: slots ({slots}) exceeds MAX_SLOTS ({MAX_SLOTS})"
        );
        assert!(
            row_h.is_finite() && row_h >= MIN_PITCH,
            "TableState::new: row_h ({row_h}) must be finite and at least {MIN_PITCH}"
        );
        let n = usize::from(slots);
        let slot_cells = (0..n).map(|_| cx.local(Slot::EMPTY)).collect();
        let look_cells = (0..n).map(|_| cx.local(SlotLook::NONE)).collect();
        Self {
            slots: slot_cells,
            looks: look_cells,
            layout: cx.local(vec![FREE; n].into_boxed_slice()),
            live: cx.local(vec![false; n].into_boxed_slice()),
            past_pool: cx.local(false),
            cursor_cell: cx.local(Cursor::default()),
            picks: cx.local(KeySet::none()),
            multi: cx.local(false),
            band: cx.local(0),
            list: ListState::with_window(cx, 0, row_h, 0.0, ListPos::default(), TABLE_WINDOW),
            sel_rect: cx.local(SlotRect::NONE),
            hover_rect: cx.local(SlotRect::NONE),
            row_h_cell: cx.local(row_h),
            owed: cx.local(0),
            revealed_at: cx.local(0),
            sort_cell: cx.local(SortSpec::KEYS),
            widths: cx.local([0; COL_IDS]),
            totals_cell: cx.local([0; MAX_TOTALS]),
            hscroll: HScroll::new(cx),
            dragging: cx.local(false),
            book: Untracked::new(Book {
                selected_slot: None,
                pivot: Pivot::None,
                pivot_at: FREE,
                pointer_slot: None,
                pending_reveal: None,
                order: Order::Keyed(Vec::new()),
                rekeyed: Vec::new(),
                rekey_at: Box::default(),
                shown: Box::default(),
                watch: u16::MAX,
                mirror_at: u32::MAX,
                mirror_owed: false,
                mirror: (u32::MAX, NO_KEY),
                revealed: None,
                gone: None,
                map: vec![NO_ENTRY; (4 * n).max(4).next_power_of_two()].into_boxed_slice(),
                next: vec![FREE; n].into_boxed_slice(),
                kept: vec![false; n].into_boxed_slice(),
                enter: Vec::with_capacity(n),
                moved: vec![FREE; n].into_boxed_slice(),
                by_old: vec![u16::MAX; n].into_boxed_slice(),
                realized: 0..0,
                stale: false,
                #[cfg(debug_assertions)]
                seen: Vec::new(),
            }),
        }
    }

    /// A fed table's state: [`Self::new`], with its rows ordered by a data
    /// worker ([`kui_data::Worker`]) and kept in a row table
    /// ([`kui_core::cells::RowTable`]) rather than in the app's state. The
    /// pool's slots show them through the app's slot cells, written by
    /// [`crate::FedSource`]. The order comes from the worker's publications
    /// ([`crate::FedSource::apply`]), never from [`Self::set_rows`].
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    #[must_use]
    pub fn fed<S: Send + 'static>(cx: &mut StateCx<'_, S>, slots: u16, row_h: f32) -> Self {
        let mut state = Self::new(cx, slots, row_h);
        let n = usize::from(slots);
        let book = state.book.get_mut();
        book.order = Order::Fed(Box::default());
        book.rekeyed = Vec::with_capacity(n);
        book.rekey_at = vec![FREE; n].into_boxed_slice();
        book.shown = vec![NO_KEY; n].into_boxed_slice();
        state
    }

    /// Replace the rows with `rows`, in the app's order. Every row is kept
    /// and reachable.
    ///
    /// Only the cells that changed are marked: a key that stays realized
    /// keeps its slot, so an append marks the slot it takes and the count,
    /// and a shift of every position moves slots (Rows' Place) and repaints
    /// only the rows that enter. The cursor's key is never modified; its
    /// selected look moves to the slot that shows it.
    ///
    /// On an anchored view (scrolled down, or the pointer over the rows), a
    /// write is read over the rows realized before it. If the ones that
    /// stay keep their order, it inserted and removed rows: the top row
    /// keeps its screen row, by its key; if its key is gone, the next row
    /// below it that stayed keeps its own screen row, so the rows below do
    /// not move. If two of them swapped places, it is a re-sort: the
    /// position is kept, so the same positions stay in view. Only realized
    /// rows are read: one row that moves from below the view to the top
    /// reads as a re-sort while every row is realized (the count within the
    /// pool: the rows on screen shift by one), and as an insert above while
    /// it was not (past the pool and out of the window: the rows on screen
    /// stay). A stored position past the end is pulled back to it. At the
    /// top with the pointer elsewhere, new rows above show.
    ///
    /// A multi-select table keeps a key these rows leave out in its set
    /// ([`Self::multi_select`]): drop it ([`Self::deselect`]) before
    /// another row takes it.
    ///
    /// # Panics
    ///
    /// On a fed table ([`Self::fed`]): its order is the worker's.
    ///
    /// In debug builds, panics if the same non-[`NO_KEY`] row key appears
    /// twice. A release build does not check: the selection,
    /// [`Self::slot_of`] and [`Self::nav`] resolve a duplicated key to one
    /// copy.
    pub fn set_rows(&mut self, marks: &mut Marks, rows: impl IntoIterator<Item = Slot>) {
        self.set_rows_said(marks, rows, None);
    }

    /// [`Self::set_rows`], told what changed: [`RowsChange::Reordered`]
    /// keeps the scroll position (the same positions stay in view, their
    /// keys may change); [`RowsChange::Shifted`] (only inserts and
    /// removes) keeps the rows on screen where they are while the view is
    /// anchored; [`RowsChange::Filtered`] (another filter) keeps the cursor's
    /// row in view, else a row that was in view, else shows the first rows.
    /// Without it, `set_rows` reads a re-sort from two realized rows that
    /// swapped places, which depends on which rows the pool realized, and a
    /// filter as a shift.
    ///
    /// # Panics
    ///
    /// As [`Self::set_rows`].
    pub fn set_rows_as(
        &mut self,
        marks: &mut Marks,
        rows: impl IntoIterator<Item = Slot>,
        change: RowsChange,
    ) {
        self.set_rows_said(marks, rows, Some(change));
    }

    fn set_rows_said(
        &mut self,
        marks: &mut Marks,
        rows: impl IntoIterator<Item = Slot>,
        change: Option<RowsChange>,
    ) {
        let anchor = self.anchor_before();
        let pointer_row = self.pointer_row();
        let hover_row = self.hover_row();
        let filtered = change == Some(RowsChange::Filtered);
        let stood = self.sel_rect.current().pos;
        let hidden = filtered && self.cursor_pos().is_none();
        {
            let cursor = self.cursor_cell.current().key;
            let book = self.book.get_mut();
            // A place kept for another cursor would name a key the app may
            // since have given to another row.
            book.gone = book.gone.filter(|gone| Some(gone.cursor) == cursor);
            let Order::Keyed(order) = &mut book.order else {
                panic!("TableState::set_rows on a fed table: its order is the worker's");
            };
            order.clear();
            order.extend(rows);
            book.stale = true;
            #[cfg(debug_assertions)]
            {
                book.seen.clear();
                for slot in order.iter() {
                    book.seen
                        .extend(slot.keys.iter().copied().filter(|&k| k != NO_KEY));
                }
                book.seen.sort_unstable();
                for pair in book.seen.windows(2) {
                    assert_ne!(
                        pair[0], pair[1],
                        "TableState::set_rows: duplicate RowKey {}",
                        pair[0]
                    );
                }
            }
        }
        let count = u32::try_from(self.book.get_mut().order.len())
            .expect("TableState::set_rows: more than u32::MAX rows");
        let (held, anchor) = if filtered {
            (self.cursor_in_view(), anchor.filter(scrolled))
        } else {
            (None, anchor)
        };
        self.list.set_count(marks, count);
        let past = count > self.pool();
        self.past_pool.set(marks, past);
        let kept = held.is_some_and(|held| self.hold_cursor(marks, held))
            || (hidden && self.show_cursor(marks))
            || match anchor {
                Some(anchor) if change != Some(RowsChange::Reordered) => {
                    self.apply_anchor(marks, anchor, change)
                }
                _ => false,
            };
        if filtered && !kept && anchor.is_some() {
            self.start_over(marks);
        }
        if stood != FREE {
            self.note_gone(stood);
        }
        self.follow_keys(marks, count);
        let vh = self.list.viewport_now();
        self.realize(marks, vh);
        self.follow_pointer(marks, pointer_row, hover_row);
    }

    /// After a new order: a reveal waiting for the first place follows its
    /// key (past the pool its rows must be realized where the key went),
    /// and the pivot follows its key (it clears when the key is gone); the
    /// realize after draws them.
    fn follow_keys(&mut self, marks: &mut Marks, count: u32) {
        if let Some(r) = self.book.get_mut().pending_reveal {
            match self.pos_in_band(r.key, r.band) {
                Some(p) if count > self.pool() => {
                    self.list.set_pos(marks, r.from);
                    self.list.reveal(marks, p, 2);
                }
                Some(_) => {}
                None => self.book.get_mut().pending_reveal = None,
            }
        }
        let pivot = self.book.get_mut().pivot;
        let (pivot, at) = self.resolve_pivot(pivot);
        let book = self.book.get_mut();
        book.pivot = pivot;
        book.pivot_at = at;
    }

    /// After a new order is realized, the pointer stays put on screen: it
    /// is over whatever row is now at its screen row (read before the
    /// order changed), and the hover goes with it.
    fn follow_pointer(
        &mut self,
        marks: &mut Marks,
        pointer_row: Option<i32>,
        hover_row: Option<i32>,
    ) {
        let top = self.top_row();
        let pointer = pointer_row.and_then(|r| self.slot_at(top.checked_add_signed(r)?));
        self.book.get_mut().pointer_slot = pointer;
        let hover = *self.hover_rect.current();
        let next_hover = match hover_row {
            Some(r) => match top.checked_add_signed(r).and_then(|p| self.slot_at(p)) {
                Some(slot) if self.slot_shows_key(slot, hover.band) => SlotRect { slot, ..hover },
                _ => SlotRect::NONE,
            },
            None => match pointer {
                Some(slot) if self.slot_shows_key(slot, 0) => SlotRect {
                    slot,
                    ..SlotRect::NONE
                },
                _ => SlotRect::NONE,
            },
        };
        self.set_hover(marks, next_hover);
    }

    /// A fed table's apply of the worker's publication in `msg` (design 1.5
    /// §3.6.3, steps 1 to 8): swap it in and hand the retired one back,
    /// then the cursor and pivot, the order the head marks (only when it
    /// changed), the count, the totals (only when a sum changed), the
    /// anchor, a reveal made for the same frame, and the realize. The
    /// caller settles the slots it re-keyed.
    ///
    /// # Panics
    ///
    /// On an app-ordered table ([`Self::new`]).
    pub(crate) fn apply_publication(&mut self, marks: &mut Marks, msg: &mut PubMsg) {
        // Read against the order on glass, before the swap.
        let anchor = self.anchor_before();
        let pointer_row = self.pointer_row();
        let hover_row = self.hover_row();
        // A reveal whose mark waits still (made since the window last
        // propagated) is for the frame this apply joins: it follows its key,
        // so an arrow and an apply in one frame show the cursor's row. An
        // older one is done with: it would scroll away from where the user
        // has scrolled since.
        let book = self.book.get_mut();
        // (No reveal waits on most applies: the marks are not scanned.)
        let revealed = if book.revealed.is_some() && self.revealed_at.marked(marks) {
            book.revealed
        } else {
            book.revealed = None;
            None
        };
        let pool = self.pool();
        let book = self.book.get_mut();
        let Order::Fed(shown) = &mut book.order else {
            panic!("a publication applied to an app-ordered table (TableState::new)");
        };
        msg.take_into(shown);
        let count = shown.count();
        let (reordered, refiltered) = (shown.reordered(), shown.refiltered());
        // Step 8: the head's mark names the order now on glass, so it
        // changes in the frame that shows it.
        let sort = shown.sort();
        // Step 4's sums, read while the box is in hand.
        let totals = *shown.totals();
        // A released key is gone for good (a later insert may reuse it):
        // the cursor on one is lost. A key the query only filtered out
        // keeps the cursor, which shows it again when it comes back.
        let cursor = *self.cursor_cell.current();
        let lost = cursor.key.is_some_and(|k| shown.released().contains(&k));
        // So are the selected ones (a filtered-out one stays selected).
        let released = shown.released();
        self.picks.edit_if(marks, |set| {
            let changed = set.release(released);
            (changed, changed)
        });
        // The order before this one.
        let was = msg.publication();
        let hidden = refiltered && cursor.key.is_some_and(|k| was.pos_of(k).is_none());
        // Kept only while the cursor is on the hidden row: the rows beside it
        // may be released, and their keys given to others, once no apply
        // follows them. Another sort puts it elsewhere, no one here knows
        // where.
        book.gone = cursor
            .key
            .filter(|&key| shown.pos_of(key).is_none() && was.sort() == sort)
            .and_then(|key| beside(was, shown, key, book.gone));
        book.stale = true;
        if lost {
            self.cursor_cell.set(
                marks,
                Cursor {
                    key: None,
                    band: cursor.band,
                },
            );
        }
        self.sort_cell.set(marks, sort);
        let (held, anchor) = if refiltered {
            (self.cursor_in_view(), anchor.filter(scrolled))
        } else {
            (None, anchor)
        };
        self.list.set_count(marks, count);
        // Step 4: the totals row's cell, marked only when a sum changed, so
        // it repaints that row alone, once a publication at most.
        write_totals(&mut self.totals_cell, marks, &totals);
        self.past_pool.set(marks, count > pool);
        let kept = held.is_some_and(|held| self.hold_cursor(marks, held))
            || (hidden && self.show_cursor(marks))
            || match anchor {
                Some(anchor) if !reordered => self.anchor_fed(marks, anchor, refiltered),
                _ => false,
            };
        if refiltered && !kept && anchor.is_some() {
            self.start_over(marks);
        }
        self.follow_keys(marks, count);
        if let Some((key, band)) = revealed
            && let Some(p) = self.book.get_mut().order.find(key, band)
        {
            self.list.reveal(marks, p, 2);
        }
        let vh = self.list.viewport_now();
        self.realize(marks, vh);
        self.follow_pointer(marks, pointer_row, hover_row);
    }

    /// A fed table's anchor after a publication of inserts and removes
    /// only: the top row's key, else the next key below it still in the
    /// order, keeps its screen row, so nothing below it moves. Read from
    /// the slots, which show the old order still. After another filter
    /// (`in_view`) only a key in view counts: one realized below the view
    /// would keep a place nobody saw. Whether one of them stayed.
    fn anchor_fed(&mut self, marks: &mut Marks, (top, within): (u32, f32), in_view: bool) -> bool {
        let in_view_to = if in_view {
            self.view_end((top, within))
        } else {
            u32::MAX
        };
        let book = self.book.get_mut();
        let Range { start, end } = book.realized;
        let Order::Fed(publication) = &book.order else {
            return false;
        };
        if top < start || top >= end {
            return false;
        }
        book.by_old.fill(u16::MAX);
        for (s, &p) in book.next.iter().enumerate() {
            if p != FREE && p >= start && p < end {
                #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
                let s = s as u16;
                book.by_old[(p - start) as usize] = s;
            }
        }
        let to = (top..end.min(in_view_to)).find_map(|old| {
            let s = book.by_old[(old - start) as usize];
            let key = *book.shown.get(usize::from(s))?;
            let p = publication.pos_of(key)?;
            Some(p.saturating_sub(old - top))
        });
        if let Some(row) = to {
            self.list.set_pos(marks, ListPos { row, within });
        }
        to.is_some()
    }

    /// Where the cursor's row is on screen, whole or in part: the rows from
    /// the view's top to it, and how far past its own top the top row is
    /// drawn. Read before a filter's new rows are counted in.
    fn cursor_in_view(&mut self) -> Option<(u32, f32)> {
        let pos = self.sel_rect.current().pos;
        let (top, within) = self.view_top();
        if pos == FREE || pos < top {
            return None;
        }
        let down = pos - top;
        let y = f64::from(down) * f64::from(self.list.pitch_now()) - f64::from(within);
        (y < f64::from(self.list.viewport_now())).then_some((down, within))
    }

    /// The position past the last row in view, whole or in part, for a view
    /// with `within` of its `top` row above it. The view is read as it was
    /// ([`Self::anchor_before`]): the new count may have pulled it back since.
    fn view_end(&mut self, (top, within): (u32, f32)) -> u32 {
        let viewport = self.list.viewport_now();
        if viewport <= 0.0 {
            return u32::MAX;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "positive; `as` saturates"
        )]
        let rows = ((within + viewport) / self.list.pitch_now()).ceil() as u32;
        top.saturating_add(rows)
    }

    /// The cursor's position among the rows, a write not realized yet
    /// included: a scan of an app-ordered table's.
    fn cursor_pos(&mut self) -> Option<u32> {
        let cursor = *self.cursor_cell.current();
        let order = &self.book.get_mut().order;
        order.find(cursor.key?, Some(cursor.band))
    }

    /// Bring the cursor's row into view, with 2 rows past it. Whether it is
    /// among the rows.
    fn show_cursor(&mut self, marks: &mut Marks) -> bool {
        let Some(p) = self.cursor_pos() else {
            return false;
        };
        self.list.reveal(marks, p, 2);
        true
    }

    /// Through another filter, the cursor's row at the place on screen it
    /// had ([`Self::cursor_in_view`]), as far as the rows above and below it
    /// reach now. Whether it is among them.
    fn hold_cursor(&mut self, marks: &mut Marks, (down, within): (u32, f32)) -> bool {
        let Some(p) = self.cursor_pos() else {
            return false;
        };
        let pos = match p.checked_sub(down) {
            Some(row) => ListPos { row, within },
            None => ListPos {
                row: 0,
                within: 0.0,
            },
        };
        self.list.set_pos(marks, pos);
        true
    }

    /// A view that kept none of its rows through another filter: to the
    /// cursor's row where it is among them, else to the top.
    fn start_over(&mut self, marks: &mut Marks) {
        self.list.set_pos(
            marks,
            ListPos {
                row: 0,
                within: 0.0,
            },
        );
        let _ = self.show_cursor(marks);
    }

    /// After an app-ordered table's new rows, not realized yet, with the
    /// cursor's row at `stood` before them: if they leave it out, its place
    /// between two rows that stayed, among those realized before.
    fn note_gone(&mut self, stood: u32) {
        let Cursor {
            key: Some(cursor),
            band,
        } = *self.cursor_cell.current()
        else {
            return;
        };
        let b = usize::from(band.min(1));
        let book = self.book.get_mut();
        let Order::Keyed(order) = &book.order else {
            return;
        };
        // Near where it was, where a shift leaves it: no scan.
        let near = stood.saturating_sub(8) as usize..order.len().min(stood as usize + 9);
        let holds = |rows: &[Slot]| rows.iter().any(|row| row.keys[b] == cursor);
        if order.get(near).is_some_and(holds) || holds(order) {
            return;
        }
        let Range { start, end } = book.realized;
        self.map_moved(start);
        let book = self.book.get_mut();
        let stayed = |old: u32| {
            let s = usize::from(book.by_old[(old - start) as usize]);
            let p = book.moved.get(s).copied().filter(|&p| p != FREE)?;
            Some(book.order.at(p).keys[b]).filter(|&key| key != NO_KEY)
        };
        let above = (start..stood).rev().find_map(stayed);
        let below = (stood + 1..end).find_map(stayed);
        book.gone = (above.is_some() || below.is_some()).then_some(Gone {
            cursor,
            above,
            below,
        });
    }

    /// The slot that shows `key` in a fed table's row table: a placed one,
    /// or the watched cursor row's. None while the slot waits for a settle:
    /// its cell may hold another key's row until then.
    pub(crate) fn shown_slot(&self, lease: &Lease<'_>, key: RowKey) -> Option<u16> {
        if key == NO_KEY {
            return None;
        }
        let book = self.book.get(lease);
        let s = book.shown.iter().position(|&k| k == key)?;
        if book.rekey_at[s] != FREE {
            return None;
        }
        u16::try_from(s).ok()
    }

    /// Take a fed table's re-keyed slots, `(slot, key)`, for a settle;
    /// [`Self::settled`] gives the list back.
    pub(crate) fn take_rekeyed(&mut self) -> Vec<(u32, u32)> {
        let book = self.book.get_mut();
        for &(slot, _) in &book.rekeyed {
            book.rekey_at[slot as usize] = FREE;
        }
        std::mem::take(&mut book.rekeyed)
    }

    /// A settle the row table refused showed none in `pairs`' slots: their
    /// keys are named again at the next realize, which takes its full path.
    #[cold]
    pub(crate) fn unsettled(&mut self, pairs: &[(u32, u32)]) {
        let book = self.book.get_mut();
        for &(slot, _) in pairs {
            book.shown[slot as usize] = NO_KEY;
        }
        // The cursor's cell needs no word: the settle's own `remirror`
        // follows, and the next full follow asks one again.
        book.stale = true;
    }

    /// The cell the fed source keeps the cursor's row in, if any: from
    /// then on a cursor or watch move asks a settle. A new cell (none
    /// before, or another) is filled at this settle.
    pub(crate) fn set_mirror(&mut self, at: Option<u32>) {
        let at = at.unwrap_or(u32::MAX);
        let book = self.book.get_mut();
        if at != book.mirror_at {
            book.mirror_at = at;
            book.mirror_owed = at != u32::MAX;
            // Nothing recorded: the next `remirror` copies a row (or the
            // blank) into the new cell.
            book.mirror = (u32::MAX - 1, NO_KEY);
        }
    }

    /// The slot the last settle saw the cursor's row in, `u32::MAX` for
    /// none: a drain into it is the cursor's row.
    pub(crate) fn mirror_slot(&mut self) -> u32 {
        self.book.get_mut().mirror.0
    }

    /// After a settle: the slot that shows the cursor's row now (band 0;
    /// settled, and `truth`, the row table, shows its key there, which a
    /// debug build checks), and so
    /// what the cursor's cell copies: `Some(slot)`, or `Some(u32::MAX)` for
    /// the blank row, when that changed since the last; `None` when it did
    /// not.
    pub(crate) fn remirror(&mut self, truth: impl Fn(u32) -> Option<u32>) -> Option<u32> {
        let cursor = *self.cursor_cell.current();
        let book = self.book.get_mut();
        book.mirror_owed = false;
        let key = cursor.key.filter(|_| cursor.band == 0).unwrap_or(NO_KEY);
        let slot = if key == NO_KEY {
            None
        } else {
            book.shown.iter().position(|&k| k == key)
        };
        #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
        let slot = slot.map(|s| s as u32);
        // After a settle the book and the row table agree on each slot the
        // book shows: a refused one shows none (`unsettled`).
        if let Some(s) = slot {
            debug_assert!(
                book.rekey_at[s as usize] == FREE && truth(s) == Some(key),
                "the cursor's slot {s} is settled and holds its key"
            );
        }
        let now = slot.map_or((u32::MAX, NO_KEY), |s| (s, key));
        if now == book.mirror {
            return None;
        }
        book.mirror = now;
        Some(now.0)
    }

    /// Give the re-keyed list back, emptied (its capacity kept).
    pub(crate) fn settled(&mut self, mut list: Vec<(u32, u32)>) {
        list.clear();
        self.book.get_mut().rekeyed = list;
    }

    /// The anchor of a `set_rows`: the top row and how far past its top the
    /// viewport is drawn, when the view is anchored (scrolled down or the
    /// pointer over the rows).
    fn anchor_before(&mut self) -> Option<(u32, f32)> {
        let count = self.list.count_now();
        let pointer_over = self.book.get_mut().pointer_slot.is_some();
        if count == 0 || (self.list.drawn_now() <= 0.0 && !pointer_over) {
            return None;
        }
        Some(self.view_top())
    }

    /// The top row, and how far past its top the viewport is drawn.
    #[inline]
    fn view_top(&mut self) -> (u32, f32) {
        let top = self.top_row();
        let pitch = self.list.pitch_now();
        #[expect(clippy::cast_possible_truncation, reason = "under a pitch")]
        let within = (self.list.drawn_now() - f64::from(top) * f64::from(pitch)) as f32;
        (top, within)
    }

    /// Keep the anchored rows on screen after a `set_rows` that only
    /// inserted and removed rows; a re-sort keeps the position. Read over
    /// the rows realized before it (the top row among them), whose slots
    /// the key map still names: one pass over the new order, no scratch
    /// the size of the rows. After another filter only a row in view counts,
    /// as in [`Self::anchor_fed`]. Whether one of them stayed.
    fn apply_anchor(
        &mut self,
        marks: &mut Marks,
        (top, within): (u32, f32),
        change: Option<RowsChange>,
    ) -> bool {
        let in_view_to = if change == Some(RowsChange::Filtered) {
            self.view_end((top, within))
        } else {
            u32::MAX
        };
        let Range { start, end } = self.book.get_mut().realized;
        if top < start || top >= end {
            return false;
        }
        self.map_moved(start);
        let book = self.book.get_mut();
        let len = (end - start) as usize;
        // Not told: a re-sort is read from two rows that stayed and
        // swapped places.
        let mut last = None;
        let told = if change.is_none() { 0 } else { len };
        for &s in &book.by_old[told..len] {
            if s == u16::MAX {
                continue;
            }
            let p = book.moved[usize::from(s)];
            if p == FREE {
                continue;
            }
            if last.is_some_and(|l| p < l) {
                return false;
            }
            last = Some(p);
        }
        // The top row, else the next row below it that stayed, kept at its
        // screen row.
        let to = (top..end.min(in_view_to)).find_map(|old| {
            let s = book.by_old[(old - start) as usize];
            let p = *book.moved.get(usize::from(s))?;
            (p != FREE).then(|| p.saturating_sub(old - top))
        });
        if let Some(row) = to {
            self.list.set_pos(marks, ListPos { row, within });
        }
        to.is_some()
    }

    /// Where the rows realized from `start` on, which an app-ordered table
    /// still names in its slots, went in its new order: each slot's new
    /// position in `moved`, and the slots by their old one in `by_old`.
    fn map_moved(&mut self, start: u32) {
        let book = self.book.get_mut();
        // Each realized row's new position: the copy nearest its old one (a
        // key shown twice is a caller bug a debug build stops).
        // Only an app-ordered table asks: a fed one reads its publication's
        // inverse.
        let Order::Keyed(order) = &book.order else {
            return;
        };
        book.moved.fill(FREE);
        for (p, row) in order.iter().enumerate() {
            #[expect(clippy::cast_possible_truncation, reason = "count <= u32::MAX")]
            let p = p as u32;
            for k in row.keys {
                if k == NO_KEY {
                    continue;
                }
                if let Some(s) = map_slot(&book.map, u64::from(k)) {
                    let s = usize::from(s);
                    let (old, was) = (book.next[s], book.moved[s]);
                    if was == FREE || p.abs_diff(old) < was.abs_diff(old) {
                        book.moved[s] = p;
                    }
                }
            }
        }
        book.by_old.fill(u16::MAX);
        for (s, &p) in book.next.iter().enumerate() {
            if p != FREE {
                #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
                let s = s as u16;
                book.by_old[(p - start) as usize] = s;
            }
        }
    }

    /// The first row drawn (whole or in part) at the viewport's top.
    fn top_row(&mut self) -> u32 {
        let pitch = f64::from(self.list.pitch_now());
        let drawn = self.list.drawn_now();
        // `as` saturates.
        let row = (drawn / pitch).floor() as u32;
        row.min(self.list.count_now().saturating_sub(1))
    }

    /// The pointer's row, counted from the top row.
    fn pointer_row(&mut self) -> Option<i32> {
        let slot = self.book.get_mut().pointer_slot?;
        self.screen_row(slot)
    }

    /// The hovered row, counted from the top row.
    fn hover_row(&mut self) -> Option<i32> {
        let slot = self.hover_rect.current().slot;
        if slot == u16::MAX {
            return None;
        }
        self.screen_row(slot)
    }

    fn screen_row(&mut self, slot: u16) -> Option<i32> {
        let pos = *self.layout.current().get(usize::from(slot))?;
        if pos == FREE {
            return None;
        }
        let top = self.top_row();
        i32::try_from(i64::from(pos) - i64::from(top)).ok()
    }

    /// The live slot at position `pos`.
    fn slot_at(&mut self, pos: u32) -> Option<u16> {
        let layout = self.layout.current();
        #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
        layout.iter().position(|&p| p == pos).map(|s| s as u16)
    }

    /// The pool's size.
    #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
    const fn pool(&self) -> u32 {
        self.slots.len() as u32
    }

    /// The rows to realize for a viewport of `vh` points: every row while
    /// they fit the pool, else the window, clipped to the pool around the
    /// top row.
    fn realized_range(&mut self, vh: f32) -> Range<u32> {
        let count = self.list.count_now();
        let pool = self.pool();
        if count <= pool {
            return 0..count;
        }
        let w = self.list.window_for(vh);
        if w.end - w.start <= pool {
            return w;
        }
        let top = self.list.pos_now().row.min(count - 1);
        let start = top.min(count - pool).max(w.start.min(count - pool));
        start..start + pool
    }

    /// Realize the rows for a viewport of `vh` points: a key that stays
    /// keeps its slot, a key that enters takes a free one, and a key that
    /// leaves frees its slot. Marks only the slots whose row changed, the
    /// layout when a position did, and the looks, cursor and hover that
    /// follow.
    fn realize(&mut self, marks: &mut Marks, vh: f32) {
        let range = self.realized_range(vh);
        let Self {
            slots,
            layout,
            live,
            cursor_cell,
            book,
            ..
        } = self;
        let book = book.get_mut();
        if range == book.realized && !book.stale {
            // The window keeps its rows, and the order is as it was: a fed
            // table's watch moves only with the cursor ([`Self::select_at`]).
            return;
        }
        book.next.fill(FREE);
        book.kept.fill(false);
        book.enter.clear();
        for p in range.clone() {
            let id = ident(&book.order.at(p), p);
            match map_slot(&book.map, id) {
                Some(s) if !book.kept[usize::from(s)] => {
                    book.kept[usize::from(s)] = true;
                    book.next[usize::from(s)] = p;
                }
                _ => book.enter.push(p),
            }
        }
        // Entering rows take the free slots, lowest first.
        let mut entering = book.enter.iter();
        for s in 0..slots.len() {
            if book.kept[s] {
                continue;
            }
            match entering.next() {
                Some(&p) => book.next[s] = p,
                None => break,
            }
        }
        book.map.fill(NO_ENTRY);
        for (s, cell) in slots.iter_mut().enumerate() {
            let p = book.next[s];
            let row = if p == FREE {
                Slot::EMPTY
            } else {
                book.order.at(p)
            };
            cell.set(marks, row);
            if p != FREE {
                #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
                let s = s as u16;
                map_insert(&mut book.map, ident(&row, p), s);
                for k in row.keys {
                    if k != NO_KEY {
                        map_insert(&mut book.map, u64::from(k), s);
                    }
                }
            }
        }
        layout.edit_if(marks, |l| {
            if **l == *book.next {
                ((), false)
            } else {
                l.copy_from_slice(&book.next);
                ((), true)
            }
        });
        live.edit_if(marks, |m| {
            let mut changed = false;
            for (m, &p) in m.iter_mut().zip(book.next.iter()) {
                changed |= *m != (p != FREE);
                *m = p != FREE;
            }
            ((), changed)
        });
        book.follow_fed(*cursor_cell.current(), &range);
        book.realized = range;
        book.stale = false;
        // A pointer or hover over a slot that now shows another row (or
        // none) is off it until the next pointer event.
        if let Some(s) = book.pointer_slot
            && !book.kept[usize::from(s)]
        {
            book.pointer_slot = None;
        }
        let hover = *self.hover_rect.current();
        if hover.slot != u16::MAX && !self.book.get_mut().kept[usize::from(hover.slot)] {
            self.set_hover(marks, SlotRect::NONE);
        }
        let cur = *self.cursor_cell.current();
        let slot = self.find_key_in_band(cur.key, cur.band);
        self.update_selected_slot(marks, slot, cur.band);
        self.refresh_looks(marks);
    }

    /// Realize for the viewport last placed.
    fn realize_now(&mut self, marks: &mut Marks) {
        let vh = self.list.viewport_now();
        self.realize(marks, vh);
    }

    /// Rows' Build boundary, past the pool: the viewport it was measured
    /// under (`vh`) may need rows the writers did not realize (it grew), or
    /// a reveal waits for it. Resolved here, before Measure and Place, so
    /// the frame that shows the viewport draws its rows.
    pub(crate) fn realize_for(&mut self, marks: &mut Marks, vh: f32) {
        self.resolve_pending(marks, vh);
        self.realize(marks, vh);
    }

    /// Resolve a reveal that waited for the viewport: from the position it
    /// was asked at, against `vh`. Dropped with its key.
    fn resolve_pending(&mut self, marks: &mut Marks, vh: f32) {
        if vh <= 0.0 {
            return;
        }
        let Some(r) = self.book.get_mut().pending_reveal.take() else {
            return;
        };
        if let Some(p) = self.pos_in_band(r.key, r.band) {
            self.list.set_pos(marks, r.from);
            self.list.reveal_in(marks, p, 2, vh);
        }
    }

    /// Each live slot's look from the selection and the pivot; marks only
    /// those that changed.
    fn refresh_looks(&mut self, marks: &mut Marks) {
        let count = self.list.count_now();
        let book = self.book.get_mut();
        let (selected, at) = (book.selected_slot, book.pivot_at);
        let band = self.cursor_cell.current().band;
        for s in 0..self.looks.len() {
            let pos = self.layout.current()[s];
            #[expect(clippy::cast_possible_truncation, reason = "slots <= MAX_SLOTS")]
            let sel = (selected == Some(s as u16) && pos != FREE).then_some(band);
            let (side, above, below) = pivot_bits(pos, at, count);
            let look = self.looks[s]
                .current()
                .with_selected(sel)
                .with_pivot(side, above, below);
            self.looks[s].set(marks, look);
        }
    }

    /// The position of `key` in `band` (or either band for `None`): its
    /// slot's while realized, else a scan of the order (a key press's cost,
    /// never a frame's).
    fn pos_in_band(&mut self, key: RowKey, band: Option<u8>) -> Option<u32> {
        self.locate(key, band).map(|(p, _)| p)
    }

    /// [`Self::pos_in_band`], with the slot that shows the key when the
    /// position was read from it.
    fn locate(&mut self, key: RowKey, band: Option<u8>) -> Option<(u32, Option<u16>)> {
        if key == NO_KEY {
            return None;
        }
        // The slots show the order last realized: a `set_rows` not realized
        // yet is read from its order.
        if !self.book.get_mut().stale
            && let Some(slot) = match band {
                Some(band) => self.find_key_in_band(Some(key), band),
                None => self.find_key_any_band(key),
            }
        {
            return Some((self.layout.current()[usize::from(slot)], Some(slot)));
        }
        self.book.get_mut().order.find(key, band).map(|p| (p, None))
    }

    /// Select `(key, band)`, marking only the old and new selected slots'
    /// looks, `cursor`, `band` (when changed), and `sel_rect`, then revealing
    /// the selected row with a 2-row margin. (A pointer selection does not
    /// reveal: its row is already under the pointer, and a reveal would move
    /// another row under it.)
    ///
    /// Returns [`Shown::Yes`] with the slot index if a slot shows `key` in
    /// `band` once revealed, or [`Shown::No`] when the key is not among the
    /// rows (the cursor is still updated, and no slot is highlighted).
    ///
    /// On a fed table, call [`Source::select`] instead: this writer holds the
    /// table only, so the slots it re-keys wait for Rows' Build, which
    /// declares every slot row again to settle them.
    ///
    /// On a multi-select table ([`Self::multi_select`]) the set follows as
    /// it does a plain click: it becomes `key` alone, `key` the anchor; for
    /// `None` it empties and has no anchor. A key in a ladder's band 1
    /// leaves it as it is.
    /// Fires no [`crate::Table::on_select`]: the app made the write.
    pub fn select(&mut self, marks: &mut Marks, key: Option<RowKey>, band: u8) -> Shown {
        let shown = self.select_picking(marks, key, band);
        self.owe(marks);
        shown
    }

    /// A writer's cursor move on a multi-select table does what the same
    /// move does with no modifiers: the set becomes the cursor's row alone,
    /// that row the anchor (nothing, and no anchor, for no cursor). A
    /// cursor in a ladder's band 1 leaves the set as it is; a single-select
    /// table has none.
    #[inline]
    fn pick_cursor(&mut self, marks: &mut Marks) {
        if !*self.multi.current() {
            return;
        }
        let cursor = *self.cursor_cell.current();
        match cursor.key {
            None => {
                let _ = self.clear_selected(marks);
            }
            Some(_) if cursor.band != 0 => {}
            Some(key) => {
                let _ = self.pick(marks, key, Gesture::Only, cursor);
            }
        }
    }

    /// [`Self::select`], its caller settling a fed table's slots.
    pub(crate) fn select_picking(
        &mut self,
        marks: &mut Marks,
        key: Option<RowKey>,
        band: u8,
    ) -> Shown {
        let shown = self.select_at(marks, key, band, true);
        self.pick_cursor(marks);
        shown
    }

    /// A fed table's slots re-keyed by a writer that holds the table only:
    /// Rows' Build settles them at its boundary, before any slot paints
    /// ([`crate::FedSource`]'s writers settle at once). Nothing for an
    /// app-ordered table.
    fn owe(&mut self, marks: &mut Marks) {
        if self.owes() {
            self.owed.edit(marks, |n| *n = n.wrapping_add(1));
        }
    }

    /// Whether a fed table's slots, or its cursor's cell, wait for a
    /// settle.
    pub(crate) fn owes(&mut self) -> bool {
        let book = self.book.get_mut();
        !book.rekeyed.is_empty() || (book.mirror_owed && book.mirror_at != u32::MAX)
    }

    /// Whether a fed table's slots wait for a settle: a source that keeps
    /// no cursor cell asks this alone.
    pub(crate) fn owes_slots(&mut self) -> bool {
        !self.book.get_mut().rekeyed.is_empty()
    }

    /// Tracked: bumped when a fed table's slots wait for a settle; Rows'
    /// Build reads it.
    pub(crate) const fn owed_local(&self) -> &Local<u32> {
        &self.owed
    }

    /// [`Self::select`], revealing the selected row only when `reveal`.
    pub(crate) fn select_at(
        &mut self,
        marks: &mut Marks,
        key: Option<RowKey>,
        band: u8,
        reveal: bool,
    ) -> Shown {
        let normalized = key.filter(|&k| k != NO_KEY);
        // A publication applied for this frame reveals no earlier key: only
        // this selection's own reveal, if it makes one.
        self.book.get_mut().revealed = None;
        self.cursor_cell.set(
            marks,
            Cursor {
                key: normalized,
                band,
            },
        );
        self.band.set(marks, band);
        // The slot the lookup found shows the key still unless the reveal
        // realized rows: then no second lookup.
        let mut found = None;
        if reveal
            && let Some(key) = normalized
            && let Some((p, slot)) = self.locate(key, Some(band))
            && !self.reveal_pos(marks, key, Some(band), p)
        {
            found = slot;
        }
        let slot = match found {
            Some(slot) => Some(slot),
            None => self.find_key_in_band(normalized, band),
        };
        self.update_selected_slot(marks, slot, band);
        // A fed table's watched row follows the cursor, which may have left
        // the window or come into it. (The one other writer of the cursor,
        // a publication's apply, realizes in full, which follows.)
        // Unless the book is stale, the slots show what the last walk gave
        // them, and only the watch can move.
        let book = self.book.get_mut();
        if matches!(book.order, Order::Fed(_)) {
            let range = book.realized.clone();
            let cursor = *self.cursor_cell.current();
            if book.stale {
                book.follow_fed(cursor, &range);
            } else {
                book.follow_watch(cursor, &range);
            }
        }
        slot.map_or(Shown::No, Shown::Yes)
    }

    /// Scroll the row showing `key` (in either band) into view with a 2-row
    /// margin without changing the selection.
    ///
    /// On a fed table, call [`Source::reveal`] instead: this writer holds the
    /// table only, so the slots it re-keys wait for Rows' Build, which
    /// declares every slot row again to settle them.
    pub fn reveal(&mut self, marks: &mut Marks, key: RowKey) -> Shown {
        let shown = self.reveal_at(marks, key);
        self.owe(marks);
        shown
    }

    /// [`Self::reveal`], its caller settling a fed table's slots.
    pub(crate) fn reveal_at(&mut self, marks: &mut Marks, key: RowKey) -> Shown {
        let Some(p) = self.pos_in_band(key, None) else {
            return Shown::No;
        };
        self.reveal_pos(marks, key, None, p);
        self.find_key_any_band(key).map_or(Shown::No, Shown::Yes)
    }

    /// Reveal position `p`, which shows `key`. Before the port places a
    /// viewport the reveal waits, by key, from the position it was asked at
    /// (past the pool its rows are realized where a top reveal puts them,
    /// meanwhile).
    ///
    /// Returns whether it realized rows: then a slot may show another key.
    fn reveal_pos(&mut self, marks: &mut Marks, key: RowKey, band: Option<u8>, p: u32) -> bool {
        let past_pool = self.list.count_now() > self.pool();
        if self.list.viewport_now() > 0.0 {
            let book = self.book.get_mut();
            book.pending_reveal = None;
            if matches!(book.order, Order::Fed(_)) {
                book.revealed = Some((key, band));
                self.revealed_at.edit(marks, |n| *n = n.wrapping_add(1));
            }
            self.list.reveal(marks, p, 2);
            // While the rows fit the pool every one is realized whatever the
            // position: only a write not realized yet leaves work, so the
            // window's check is skipped.
            if past_pool || self.book.get_mut().stale {
                self.realize_now(marks);
                return true;
            }
            return false;
        }
        let from = match self.book.get_mut().pending_reveal {
            Some(r) => r.from,
            None => self.list.pos_now(),
        };
        self.book.get_mut().pending_reveal = Some(PendingReveal { key, band, from });
        if past_pool {
            self.list.set_pos(marks, from);
            self.list.reveal(marks, p, 2);
            self.realize_now(marks);
            return true;
        }
        false
    }

    /// Place or clear the ladder's pivot line, updating `pivot_at` and only
    /// the slots whose pivot side or edge bits changed.
    ///
    /// A [`Pivot::Above`] key must be among the rows: write them
    /// ([`Self::set_rows`]) first, since a key not among them clears the
    /// pivot rather than waiting for the key.
    pub fn set_pivot(&mut self, marks: &mut Marks, pivot: Pivot) {
        let (pivot, at) = self.resolve_pivot(pivot);
        self.apply_pivot(marks, pivot, at);
    }

    /// Evaluate navigation verb `verb` over the rows in their order and the
    /// current [`Cursor`], calling [`Self::select`] on movement.
    ///
    /// On a fed table, call [`Source::nav`] instead: this writer holds the
    /// table only, so the slots it re-keys wait for Rows' Build, which
    /// declares every slot row again to settle them.
    ///
    /// On a multi-select table a move, or an up or down verb at the edge,
    /// makes the set the cursor's row alone, as an arrow key does
    /// ([`Self::select`]); a cursor in a ladder's band 1 leaves the set as
    /// it is. Fires no
    /// [`crate::Table::on_select`].
    pub fn nav(&mut self, marks: &mut Marks, verb: Nav) -> NavOutcome {
        let outcome = self.nav_picking(marks, verb);
        self.owe(marks);
        outcome
    }

    /// [`Self::nav`], its caller settling a fed table's slots.
    #[inline]
    pub(crate) fn nav_picking(&mut self, marks: &mut Marks, verb: Nav) -> NavOutcome {
        let outcome = self.nav_at(marks, verb);
        // A single-select table tests the flag alone.
        if !*self.multi.current() {
            return outcome;
        }
        let edge = matches!(outcome, NavOutcome::Edge) && verb.is_vertical();
        if matches!(outcome, NavOutcome::Moved(_)) || edge {
            self.pick_cursor(marks);
        }
        outcome
    }

    /// [`Self::nav`], its caller settling a fed table's slots.
    pub(crate) fn nav_at(&mut self, marks: &mut Marks, verb: Nav) -> NavOutcome {
        let count = self.list.count_now();
        if count == 0 {
            return NavOutcome::Empty;
        }
        let cur = *self.cursor_cell.current();
        let Some(cur_key) = cur.key else {
            return self.nav_select_first_visible(marks, cur.band);
        };
        let Some(cur_pos) = self.pos_in_band(cur_key, Some(cur.band)) else {
            return NavOutcome::Lost;
        };
        let band = cur.band;
        let b = usize::from(band.min(1));
        let page = if matches!(verb, Nav::PageUp | Nav::PageDown) {
            self.page_step()
        } else {
            0
        };
        let order = &self.book.get_mut().order;
        let at = |p: u32| order.at(p).keys[b];
        let target: Option<(RowKey, u8)> = match verb {
            Nav::Left => {
                let key = order.at(cur_pos).keys[0];
                (band == 1 && key != NO_KEY).then_some((key, 0))
            }
            Nav::Right => {
                let key = order.at(cur_pos).keys[1];
                (band == 0 && key != NO_KEY).then_some((key, 1))
            }
            Nav::Home => order
                .end(b, false)
                .filter(|&p| p != cur_pos)
                .map(|p| (at(p), band)),
            Nav::End => order
                .end(b, true)
                .filter(|&p| p != cur_pos)
                .map(|p| (at(p), band)),
            Nav::Up | Nav::Down | Nav::By(_) | Nav::PageUp | Nav::PageDown => {
                let step = match verb {
                    Nav::Up => -1_i32,
                    Nav::Down => 1,
                    Nav::By(delta) => i32::from(delta),
                    Nav::PageUp => -page,
                    Nav::PageDown => page,
                    _ => unreachable!(),
                };
                order.step(cur_pos, b, step).map(|k| (k, band))
            }
        };
        let Some((next_key, next_band)) = target else {
            return NavOutcome::Edge;
        };
        // A release build may hold a key twice: a step onto a later copy
        // resolves to the first, so the cursor would not move.
        if next_key == cur_key && next_band == band {
            return NavOutcome::Edge;
        }
        let _ = self.select_at(marks, Some(next_key), next_band, true);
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

    /// The slot showing `key` (in either band), or `None` if `key` is
    /// [`NO_KEY`] or not realized. A key keeps its slot while it stays
    /// realized, whatever its position.
    #[must_use]
    pub fn slot_of(&self, lease: &Lease<'_>, key: RowKey) -> Option<u16> {
        if key == NO_KEY {
            return None;
        }
        map_slot(&self.book.get(lease).map, u64::from(key))
    }

    /// The position slot `slot` shows, or `None` while it shows no row.
    #[must_use]
    pub fn slot_pos(&self, lease: &Lease<'_>, slot: u16) -> Option<u32> {
        let pos = *self.layout.get(lease).get(usize::from(slot))?;
        (pos != FREE).then_some(pos)
    }

    /// The table's scroll position (outside the phases).
    #[must_use]
    pub fn pos(&self, lease: &Lease<'_>) -> ListPos {
        self.list.pos(lease)
    }

    /// Testing: the key at position `p` in a fed table's order (`None` past
    /// it, or for an app-ordered table).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn fed_key_at(&self, lease: &Lease<'_>, p: u32) -> Option<RowKey> {
        match &self.book.get(lease).order {
            Order::Fed(publication) => publication.order().get(p as usize).copied(),
            Order::Keyed(_) => None,
        }
    }

    /// Testing: whether the rows last realized cover `rows` rows from the
    /// top row (fewer at the end).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn realized_covers(&self, lease: &Lease<'_>, rows: u32) -> bool {
        let realized = &self.book.get(lease).realized;
        let top = self.list.pos(lease).row;
        let end = top
            .saturating_add(rows)
            .min(*self.list.count_local().get(lease));
        realized.start <= top && end <= realized.end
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

    /// Read the row count outside the phases.
    #[must_use]
    pub fn count(&self, lease: &Lease<'_>) -> u32 {
        self.list.count(lease)
    }

    /// Read the pivot's position (`0..count` for `Above`, `count` for `End`,
    /// or `u32::MAX` when no pivot is active) outside the phases.
    #[must_use]
    pub fn pivot_at(&self, lease: &Lease<'_>) -> u32 {
        self.book.get(lease).pivot_at
    }

    /// The order the head marks, outside the phases: a fed table's newest
    /// publication's, else the last [`Self::set_sort`] (by key, lowest
    /// first, before any).
    #[must_use]
    pub fn sort(&self, lease: &Lease<'_>) -> SortSpec {
        *self.sort_cell.get(lease)
    }

    /// The order an app-ordered table's rows are in, for the head's mark:
    /// [`crate::Table::on_sort`] names the order a click asks for, and the
    /// app writes the order it put the rows in here, in the same update as
    /// [`Self::set_rows`]. Only the head repaints, and only when it
    /// changed; returns whether it did. On a fed table each publication
    /// writes its own order, which replaces this.
    pub fn set_sort(&mut self, marks: &mut Marks, sort: SortSpec) -> bool {
        self.sort_cell.set(marks, sort)
    }

    /// The sums the totals row shows ([`crate::Table::totals`]), outside
    /// the phases: a fed table's newest publication's, exact sums over the
    /// rows its query keeps, in the spec's minor units; else the last
    /// [`Self::set_totals`] (all `0` before any).
    ///
    /// A fed table's totals lag the values its rows show by up to one
    /// publication: a write to a shown row reaches its slot in its own
    /// frame, and the sums with the worker's next publication.
    #[must_use]
    pub fn totals(&self, lease: &Lease<'_>) -> [i128; MAX_TOTALS] {
        *self.totals_cell.get(lease)
    }

    /// Set the sums an app-ordered table's totals row shows. Write them in
    /// the same update as [`Self::set_rows`], so the row and the rows show
    /// one state. Only the totals row repaints, and only when a sum
    /// changed; returns whether one did.
    ///
    /// # Panics
    ///
    /// On a fed table ([`Self::fed`]): its sums are the worker's.
    pub fn set_totals(&mut self, marks: &mut Marks, totals: [i128; MAX_TOTALS]) -> bool {
        assert!(
            matches!(self.book.get_mut().order, Order::Keyed(_)),
            "TableState::set_totals on a fed table: its totals are the worker's"
        );
        write_totals(&mut self.totals_cell, marks, &totals)
    }

    /// The sums the totals row reads.
    pub(crate) const fn totals_local(&self) -> &Local<[i128; MAX_TOTALS]> {
        &self.totals_cell
    }

    /// How far a table that pins its first column ([`crate::Table::pinned`])
    /// shows its other columns scrolled sideways, in points from their
    /// start, outside the phases: the offset its panes draw, clamped to
    /// what their widths leave to scroll, so `0` while they fit the table.
    #[must_use]
    pub fn sideways(&self, lease: &Lease<'_>) -> f32 {
        ScrollModel::shown(&self.hscroll, lease, ScrollAxes::Horizontal).offset[0]
    }

    /// Scroll a pinned table's other columns sideways to `x` points from
    /// their start (`0` for one that is not finite or is negative). The
    /// panes draw it clamped to what their widths leave to scroll. Only the
    /// panes' three ports run (their Props): no Paint. A table whose
    /// columns fit holds the offset at `0`: on a whole table (or one that
    /// pins nothing) this stores nothing and returns false, and one whose
    /// columns come back inside it returns to `0`. A state no split table
    /// has shown yet stores nothing either: an app that opens a table
    /// scrolled sideways sets the offset after its first frame. A split
    /// table that unmounts keeps the offset for its next mount, which shows
    /// it if it splits too and returns to `0` if its columns fit. Returns
    /// whether the offset asked for changed.
    pub fn set_sideways(&mut self, marks: &mut Marks, x: f32) -> bool {
        self.hscroll.set_x(marks, x)
    }

    /// What the rows' sideways port last published: the other columns'
    /// width and the port's box (zero while the table is whole), for
    /// tests.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn sideways_extent(&self, lease: &Lease<'_>) -> kui_widgets::ScrollExtent {
        self.hscroll.extent(lease)
    }

    pub(crate) const fn sideways_ref(&self) -> &HScroll {
        &self.hscroll
    }

    pub(crate) const fn sideways_mut(&mut self) -> &mut HScroll {
        &mut self.hscroll
    }

    /// Whether a resize drag holds the head (a split table's Measure).
    pub(crate) const fn dragging_local(&self) -> &Local<bool> {
        &self.dragging
    }

    /// A resize drag on a pinned table's head began (`true`) or ended.
    pub(crate) fn set_dragging(&mut self, marks: &mut Marks, on: bool) {
        self.dragging.set(marks, on);
    }

    /// The width in points of the column whose [`Col::id`] is `id`, outside
    /// the phases: `None` while it takes its own ([`Col::chars`]), as one
    /// the user has not resized does.
    ///
    /// A width belongs to the column's id, not to its place: it follows the
    /// column when the app reorders its columns, and it is kept while this
    /// state lives, also while the table shows no column with that id (one
    /// that leaves and comes back shows at it again) and while no table is
    /// mounted over the state.
    #[must_use]
    pub fn column_width(&self, lease: &Lease<'_>, id: u8) -> Option<u16> {
        match self.widths.get(lease)[usize::from(id)] {
            0 => None,
            width => Some(width),
        }
    }

    /// Set the width in points of the column whose [`Col::id`] is `id`, or
    /// give it back its own with `None` (`Some(0)` is the same as `None`).
    /// The head and every realized slot lay out their columns again, once,
    /// in the next frame; a width under the head's least is kept as set and
    /// laid out at that least. It fires no [`crate::Table::on_resize`]: the
    /// app made the write. Returns whether the width changed.
    pub fn set_column_width(&mut self, marks: &mut Marks, id: u8, width: Option<u16>) -> bool {
        let width = width.unwrap_or(0);
        self.widths.edit_if(marks, |widths| {
            let at = &mut widths[usize::from(id)];
            let changed = *at != width;
            *at = width;
            (changed, changed)
        })
    }

    /// Every column id with a width of its own, and that width in points,
    /// ids ascending, outside the phases: what an app keeps with its
    /// settings to give back with [`Self::set_column_widths`]. Ids the
    /// table does not show now are among them ([`Self::column_width`]).
    /// Borrows the state and allocates nothing.
    pub fn column_widths<'a>(
        &'a self,
        lease: &Lease<'_>,
    ) -> impl Iterator<Item = (u8, u16)> + use<'a> {
        let widths: &'a [u16; COL_IDS] = self.widths.get(lease);
        (0..=u8::MAX)
            .zip(widths.iter())
            .filter(|&(_, &width)| width != 0)
            .map(|(id, &width)| (id, width))
    }

    /// Replace every column's width with `widths`, `(id, points)` pairs as
    /// [`Self::column_widths`] gives them: afterwards exactly the ids named
    /// have widths of their own (a pair whose width is `0` names the
    /// column's own; of two pairs for one id, the later wins), and every
    /// other id takes its own again; `std::iter::empty()` gives every
    /// column its own back. One write: the head and every realized slot lay
    /// out their columns again, once. It fires no
    /// [`crate::Table::on_resize`]. Returns whether any width changed.
    pub fn set_column_widths(
        &mut self,
        marks: &mut Marks,
        widths: impl IntoIterator<Item = (u8, u16)>,
    ) -> bool {
        let mut next = [0_u16; COL_IDS];
        for (id, width) in widths {
            next[usize::from(id)] = width;
        }
        self.widths.set(marks, next)
    }

    /// Make this a multi-select table ([`Selection::Multi`]) that can select
    /// the keys below `keys`: its set is allocated here, once (`keys / 8`
    /// bytes, 12.5 KB at 100,000), and no gesture or writer allocates
    /// after. A fed table passes its row table's capacity. A key at or past
    /// `keys` is never selected: a debug build stops where a gesture or a
    /// writer would take one. A two-band table selects band 0's keys.
    ///
    /// A fed table drops a key from the set when its worker releases it
    /// (its rows are gone for good). An app-ordered table keeps a key the
    /// app took out of its rows: it is the app's to drop
    /// ([`Self::deselect`]) before it gives the key to another row.
    ///
    /// # Panics
    ///
    /// If `keys` is `0`.
    #[must_use]
    pub fn multi_select<S: Send + 'static>(mut self, cx: &mut StateCx<'_, S>, keys: u32) -> Self {
        assert!(keys > 0, "TableState::multi_select: keys is 0");
        self.picks = cx.local(KeySet::with_keys(keys));
        self.multi = cx.local(true);
        self
    }

    /// Whether the table selects one row or many ([`Self::multi_select`]).
    #[must_use]
    pub fn selection(&self, lease: &Lease<'_>) -> Selection {
        self.picks.get(lease).mode()
    }

    /// Whether `key` is selected: in the set of a multi-select table, the
    /// cursor's key on a single-select one. A selected key the order does
    /// not show (a filter hides it) is still selected.
    #[must_use]
    pub fn is_selected(&self, lease: &Lease<'_>, key: RowKey) -> bool {
        let picks = self.picks.get(lease);
        match picks.mode() {
            Selection::Multi => picks.contains(key),
            Selection::Single => key != NO_KEY && self.cursor_cell.get(lease).key == Some(key),
        }
    }

    /// The selected rows the table shows, in its order: what the user sees
    /// selected, and what an app's "delete selected" takes. A selected row
    /// a filter hides is not among them ([`Self::selected_all`] gives it).
    /// On a multi-select table, one pass over the order; on a single-select
    /// one, the cursor's key when the order shows it, in the cursor's band
    /// (a find of it in the order: a scan of an app-ordered one, a lookup
    /// in a fed one).
    pub fn selected<'a>(&'a self, lease: &'a Lease<'_>) -> impl Iterator<Item = RowKey> + 'a {
        let order = &self.book.get(lease).order;
        let picks = self.picks.get(lease);
        let (walk, single) = match picks.mode() {
            Selection::Multi => (order.len(), None),
            Selection::Single => {
                let cursor = self.cursor_cell.get(lease);
                let shown = cursor
                    .key
                    .filter(|&key| key != NO_KEY && order.find(key, Some(cursor.band)).is_some());
                (0, shown)
            }
        };
        order_keys(order)
            .take(walk)
            .filter(move |&key| picks.contains(key))
            .chain(single)
    }

    /// Every selected row, those a filter hides included, in key order
    /// (the cursor's key on a single-select table).
    pub fn selected_all<'a>(&'a self, lease: &'a Lease<'_>) -> impl Iterator<Item = RowKey> + 'a {
        let picks = self.picks.get(lease);
        let single = match picks.mode() {
            Selection::Single => self.cursor_cell.get(lease).key,
            Selection::Multi => None,
        };
        picks.iter().chain(single)
    }

    /// How many rows are selected, those a filter hides included, and on
    /// an app-ordered table the keys the app took out of its rows and has
    /// not dropped ([`Self::deselect`]).
    #[must_use]
    pub fn selected_count(&self, lease: &Lease<'_>) -> u32 {
        let picks = self.picks.get(lease);
        match picks.mode() {
            Selection::Multi => picks.count(),
            Selection::Single => u32::from(self.cursor_cell.get(lease).key.is_some()),
        }
    }

    /// Select exactly `keys` on a multi-select table (none on a
    /// single-select one, whose selection is the cursor: [`Self::select`]).
    /// The anchor is dropped (the next Shift gesture runs from the
    /// cursor's row) and the cursor stays. Fires no
    /// [`crate::Table::on_select`]. Returns whether the set changed; a key
    /// given twice is selected once.
    pub fn set_selected(
        &mut self,
        marks: &mut Marks,
        keys: impl IntoIterator<Item = RowKey, IntoIter: Clone>,
    ) -> bool {
        let keys = keys.into_iter();
        self.picks.edit_if(marks, |set| {
            let changed = set.mode() == Selection::Multi && set.every(keys);
            (changed, changed)
        })
    }

    /// Drop `keys` from a multi-select table's set (nothing on a
    /// single-select one): the keys of rows the app took out of an
    /// app-ordered table, before it gives one to another row
    /// ([`Self::multi_select`]). The others stay selected; the anchor is
    /// dropped if it is one of them (the next Shift gesture runs from the
    /// cursor's row), and the cursor stays. A key not selected is passed
    /// over. Fires no [`crate::Table::on_select`] and allocates nothing.
    /// Returns whether the set changed.
    pub fn deselect(&mut self, marks: &mut Marks, keys: &[RowKey]) -> bool {
        self.picks.edit_if(marks, |set| {
            let changed = set.release(keys);
            (changed, changed)
        })
    }

    /// Select every row the table shows, as Command-A does, on a
    /// multi-select table: the set becomes the rows shown, so a row a
    /// filter hides leaves it. Unlike a key the app took out of a keyed
    /// table's rows, which stays ([`Self::multi_select`]): a later "delete
    /// selected" must never reach a row the user cannot see. The anchor is
    /// dropped (the next Shift gesture runs from the cursor's row) and the
    /// cursor stays. Fires no [`crate::Table::on_select`]. Returns whether
    /// the set changed.
    pub fn select_all(&mut self, marks: &mut Marks) -> bool {
        let order = &self.book.get_mut().order;
        self.picks.edit_if(marks, |set| {
            let changed = set.mode() == Selection::Multi && set.every(order_keys(order));
            (changed, changed)
        })
    }

    /// Select nothing on a multi-select table; the cursor stays. Fires no
    /// [`crate::Table::on_select`]. Returns whether the set changed.
    pub fn clear_selected(&mut self, marks: &mut Marks) -> bool {
        self.picks.edit_if(marks, |set| {
            let changed = set.every(std::iter::empty());
            (changed, changed)
        })
    }

    pub(crate) const fn picks_local(&self) -> &Local<KeySet> {
        &self.picks
    }

    pub(crate) const fn multi_local(&self) -> &Local<bool> {
        &self.multi
    }

    /// Testing: the set's source id, as `Phases::reads` lists a read of it.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn picks_src(&self) -> u32 {
        self.picks.src()
    }

    pub(crate) const fn cursor_local(&self) -> &Local<Cursor> {
        &self.cursor_cell
    }

    /// A click's or a key's change to the set of a multi-select table at
    /// `key`: one row, a Command-click's toggle, a Shift gesture's range
    /// from the anchor, or with none from `before` (the cursor before the
    /// gesture), added to the set with Command too. Whether the set
    /// changed; a single-select table's never does.
    pub(crate) fn pick(
        &mut self,
        marks: &mut Marks,
        key: RowKey,
        gesture: Gesture,
        before: Cursor,
    ) -> bool {
        if self.picks.current().mode() == Selection::Single {
            return false;
        }
        let order = &self.book.get_mut().order;
        self.picks.edit_if(marks, |set| {
            let changed = match gesture {
                Gesture::Only => set.only(key),
                Gesture::Toggle => set.toggle(key),
                Gesture::Range { add } => {
                    // No anchor (a fresh set, or one Command-A or a writer
                    // of the set left): the range runs from the cursor's
                    // row before the gesture, which becomes the anchor, as
                    // NSTableView extends from the focused row.
                    if set.anchor() == NO_KEY
                        && before.band == 0
                        && let Some(from) = before.key
                    {
                        set.anchor_on(from);
                    }
                    match range_of(order, set.anchor(), key) {
                        Some(range) => set.range(range, add),
                        // The anchor left the order, or there is none and
                        // no cursor: a plain click.
                        None if add => set.toggle(key),
                        None => set.only(key),
                    }
                }
                Gesture::All => set.every(order_keys(order)),
            };
            (changed, changed)
        })
    }

    /// The slot pool's size, chosen at [`TableState::new`].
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

    /// The order the rows on glass are in, which the head marks.
    pub(crate) const fn sort_local(&self) -> &Local<SortSpec> {
        &self.sort_cell
    }

    /// The columns' widths by [`Col::id`], `0` for a column's own.
    pub(crate) const fn widths_local(&self) -> &Local<[u16; COL_IDS]> {
        &self.widths
    }

    pub(crate) fn slots_slice(&self) -> &[Local<Slot>] {
        &self.slots
    }

    pub(crate) const fn layout_local(&self) -> &Local<Box<[u32]>> {
        &self.layout
    }

    pub(crate) const fn live_local(&self) -> &Local<Box<[bool]>> {
        &self.live
    }

    pub(crate) const fn past_pool_local(&self) -> &Local<bool> {
        &self.past_pool
    }

    pub(crate) const fn list_ref(&self) -> &ListState {
        &self.list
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

    /// Whether slot `slot` shows a key in `band`.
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

    /// Whether `key` is among the rows (a key on glass a pointer binds).
    pub(crate) fn holds_key(&mut self, key: RowKey) -> bool {
        self.pos_in_band(key, None).is_some()
    }

    pub(crate) fn cursor_current(&mut self) -> Cursor {
        *self.cursor_cell.current()
    }

    /// If the current cursor names a key a live slot displays, return
    /// `Some((key, band, slot))`.
    pub(crate) fn shown_cursor(&mut self) -> Option<(RowKey, u8, u16)> {
        let cur = *self.cursor_cell.current();
        let key = cur.key?;
        let slot = self.find_key_in_band(Some(key), cur.band)?;
        Some((key, cur.band, slot))
    }

    /// The wheel's, the keys' and the track's move ([`ScrollAt::scroll_by`]):
    /// the list's move, then the rows it brings in. A scroll ends a reveal
    /// that waited for the first place.
    pub(crate) fn scroll_rows_by(
        &mut self,
        marks: &mut Marks,
        axes: ScrollAxes,
        d: [f32; 2],
    ) -> [f32; 2] {
        let book = self.book.get_mut();
        book.pending_reveal = None;
        book.revealed = None;
        let moved = ScrollModel::scroll_by(&mut self.list, marks, axes, d);
        self.realize_now(marks);
        moved
    }

    /// The thumb's move ([`ScrollAt::set_fraction`]), as [`Self::scroll_rows_by`].
    pub(crate) fn rows_to_fraction(&mut self, marks: &mut Marks, axis: Axis, f: f64) {
        let book = self.book.get_mut();
        book.pending_reveal = None;
        book.revealed = None;
        ScrollModel::set_fraction(&mut self.list, marks, axis, f);
        self.realize_now(marks);
    }

    /// The port's Place boundary ([`ScrollAt::place`]). While the rows fit
    /// the pool every one is realized, so a reveal that waited for the
    /// viewport moves the position only (Props reads it). Past the pool,
    /// Rows' Build boundary realized for this viewport already
    /// ([`Self::realize_for`]): realizing here would move slots after Place
    /// ran.
    pub(crate) fn placed_at(&mut self, marks: &mut Marks, placed: Placed) {
        ScrollModel::place(&mut self.list, marks, placed);
        if self.list.count_now() <= self.pool() {
            self.resolve_pending(marks, placed.extent.viewport.height);
        }
    }

    /// The rows the viewport last placed shows whole, at least one.
    fn page_step(&mut self) -> i32 {
        let pitch = self.list.pitch_now();
        let vh = self.list.viewport_now();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "vh >= 0 and pitch >= 1; `as` saturates"
        )]
        let rows = (vh / pitch).floor().max(0.0) as u32;
        i32::try_from(rows.saturating_sub(1).max(1)).unwrap_or(i32::MAX)
    }

    fn find_key_any_band(&mut self, key: RowKey) -> Option<u16> {
        if key == NO_KEY {
            return None;
        }
        map_slot(&self.book.get_mut().map, u64::from(key))
    }

    fn find_key_in_band(&mut self, key: Option<RowKey>, band: u8) -> Option<u16> {
        let target = key.filter(|&k| k != NO_KEY)?;
        let b = usize::from(band);
        if b >= 2 {
            return None;
        }
        let slot = map_slot(&self.book.get_mut().map, u64::from(target))?;
        (self.slots[usize::from(slot)].current().keys[b] == target).then_some(slot)
    }

    /// A key's move with the cursor on a row the table no longer shows
    /// ([`NavOutcome::Lost`]: a filter hides it): to the row below where it
    /// stood ([`Gone`]) or, for a move up, the one above; with none on that
    /// side, the one on the other. Home and End go to the ends. With no row
    /// near that stayed, the first in view, as with no cursor.
    /// ([`Self::nav`], a writer's, answers `Lost` and leaves the move to the
    /// app.)
    pub(crate) fn nav_beside(&mut self, marks: &mut Marks, verb: Nav) -> NavOutcome {
        let Cursor { key, band } = *self.cursor_cell.current();
        let b = usize::from(band.min(1));
        let to = if matches!(verb, Nav::Home | Nav::End) {
            let order = &self.book.get_mut().order;
            order.end(b, verb == Nav::End).map(|p| order.at(p).keys[b])
        } else {
            let gone = self.book.get_mut().gone.filter(|g| Some(g.cursor) == key);
            let sides = gone.map_or([None; 2], |gone| match verb {
                Nav::Up | Nav::PageUp => [gone.above, gone.below],
                _ => [gone.below, gone.above],
            });
            // An app-ordered table's may have left since.
            let mut there = |key: &RowKey| self.pos_in_band(*key, Some(band)).is_some();
            sides.into_iter().flatten().find(|key| there(key))
        };
        let Some(key) = to else {
            return self.nav_select_first_visible(marks, band);
        };
        let _ = self.select_at(marks, Some(key), band, true);
        NavOutcome::Moved(Cursor {
            key: Some(key),
            band,
        })
    }

    fn nav_select_first_visible(&mut self, marks: &mut Marks, preferred_band: u8) -> NavOutcome {
        let count = self.list.count_now();
        let pitch = f64::from(self.list.pitch_now());
        let drawn = self.list.drawn_now();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "drawn >= 0; `as` saturates"
        )]
        let first_vis = (((drawn / pitch) - 1e-4).ceil().max(0.0) as u32).min(count - 1);
        let pref = usize::from(preferred_band.min(1));
        let alt = 1 - pref;
        let order = &self.book.get_mut().order;
        let pick = |p: u32| -> Option<(RowKey, u8)> {
            let keys = order.at(p).keys;
            #[expect(clippy::cast_possible_truncation, reason = "a band is 0 or 1")]
            if keys[pref] != NO_KEY {
                Some((keys[pref], pref as u8))
            } else if keys[alt] != NO_KEY {
                Some((keys[alt], alt as u8))
            } else {
                None
            }
        };
        let found = (first_vis..count).chain(0..first_vis).find_map(pick);
        let Some((key, band)) = found else {
            return NavOutcome::Empty;
        };
        let _ = self.select_at(marks, Some(key), band, true);
        NavOutcome::Moved(Cursor {
            key: Some(key),
            band,
        })
    }

    /// `pivot` over the rows: the pivot to store (an `Above` whose key is
    /// not among the rows is cleared) and its position ([`FREE`] for none).
    fn resolve_pivot(&mut self, pivot: Pivot) -> (Pivot, u32) {
        let count = self.list.count_now();
        let at = match pivot {
            Pivot::None => FREE,
            Pivot::Above(key) => self.pos_in_band(key, None).unwrap_or(FREE),
            Pivot::End if count > 0 => count,
            Pivot::End => FREE,
        };
        match pivot {
            Pivot::Above(_) if at == FREE => (Pivot::None, FREE),
            other => (other, at),
        }
    }

    /// Store the resolved `pivot` at `at` and rewrite only the looks whose
    /// pivot bits changed.
    fn apply_pivot(&mut self, marks: &mut Marks, pivot: Pivot, at: u32) {
        let book = self.book.get_mut();
        let old = book.pivot_at;
        book.pivot = pivot;
        book.pivot_at = at;
        if old == FREE && at == FREE {
            return;
        }
        self.refresh_looks(marks);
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
                    pos: self.layout.current()[i],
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
    /// Where the rows live.
    rows: Rows<S, R>,
}

/// Where a [`Source`]'s rows live.
enum Rows<S, R> {
    /// In the app's state, one cell a key: the total getter.
    Keyed(fn(&S, RowKey) -> &Local<R>),
    /// In a row table, shown through the app's slot cells: the fed
    /// source's `fn`s, by value (a `&'static` one would ask `S: 'static`
    /// and `R: 'static` of every type that holds a source).
    Fed(FedSource<S, R>),
}

impl<S, R> Clone for Rows<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for Rows<S, R> {}

impl<S, R> Clone for Source<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for Source<S, R> {}

impl<S, R> PartialEq for Source<S, R> {
    fn eq(&self, other: &Self) -> bool {
        self.table == other.table
            && match (self.rows, other.rows) {
                (Rows::Keyed(a), Rows::Keyed(b)) => std::ptr::fn_addr_eq(a, b),
                (Rows::Fed(a), Rows::Fed(b)) => a == b,
                _ => false,
            }
    }
}

impl<S, R> Eq for Source<S, R> {}

impl<S, R> fmt::Debug for Source<S, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("Source");
        d.field("table", &self.table);
        match self.rows {
            Rows::Keyed(row) => d.field("row", &(row as *const ())),
            Rows::Fed(fed) => d.field("fed", &fed),
        };
        d.finish()
    }
}

impl<S, R> Source<S, R> {
    /// A worker-ordered table's source: the [`TableState`] lens (a
    /// [`TableState::fed`]) and its rows ([`FedSource`]), which live in a
    /// row table and show through the app's slot cells.
    #[must_use]
    pub const fn fed(table: Lens<S, TableState>, fed: &'static FedSource<S, R>) -> Self {
        Self {
            table,
            rows: Rows::Fed(*fed),
        }
    }

    /// The cell slot `slot` paints its row from, while it shows `key`: the
    /// key's own cell, or a fed table's slot cell.
    #[inline]
    pub(crate) fn row_cell<'s>(&self, state: &'s S, slot: u16, key: RowKey) -> &'s Local<R> {
        match self.rows {
            Rows::Keyed(row) => row(state, key),
            Rows::Fed(fed) => fed.cell(state, slot),
        }
    }

    /// A fed table's source.
    pub(crate) const fn fed_source(&self) -> Option<&FedSource<S, R>> {
        match &self.rows {
            Rows::Keyed(_) => None,
            Rows::Fed(fed) => Some(fed),
        }
    }

    /// Settle a fed table's re-keyed slots (nothing for an app-ordered
    /// one): after every writer that holds the whole state.
    #[inline]
    pub(crate) fn settle(&self, state: &mut S, marks: &mut Marks) {
        if let Rows::Fed(fed) = self.rows {
            fed.settle(state, marks);
        }
    }

    /// Bind a fed table to its source's cursor cell, or to none (nothing
    /// for an app-ordered one): Rows' Build, before its settle.
    pub(crate) fn bind_mirror(&self, state: &mut S) {
        if let Rows::Fed(fed) = self.rows {
            fed.bind_mirror(state);
        }
    }
}

impl<S: State, R> Source<S, R> {
    /// An app-ordered table's source: the [`TableState`] lens and the
    /// total row getter. The app passes the order with
    /// [`TableState::set_rows`].
    ///
    /// The getter must be total: an unknown key returns the app's sentinel
    /// row rather than panicking. Mark the item `#[inline(never)]` so two
    /// `Source`s in different codegen units compare equal by address.
    #[must_use]
    pub const fn keyed(table: Lens<S, TableState>, row: fn(&S, RowKey) -> &Local<R>) -> Self {
        Self {
            table,
            rows: Rows::Keyed(row),
        }
    }

    /// The cell that shows `key`'s row: an app-ordered table's own for the
    /// key; a fed table's slot cell while a slot shows the key (in the
    /// window, or the cursor's row out of it), else `None`. It takes a
    /// [`Lease`], so a handler or the app's code looks the cell up, not a
    /// phase. On a fed table the slot that shows a key changes as the window
    /// and the order move: look it up again after a scroll or an apply
    /// rather than keep the cell.
    #[must_use]
    pub fn row_of<'s>(&self, lease: &Lease<'_>, state: &'s S, key: RowKey) -> Option<&'s Local<R>> {
        match self.rows {
            Rows::Keyed(row) => Some(row(state, key)),
            Rows::Fed(fed) => {
                let slot = self.table.get(state).shown_slot(lease, key)?;
                Some(fed.cell(state, slot))
            }
        }
    }

    /// Address row `key` as a [`LensAt`] that any `of(..)` widget (such as
    /// `Label::of`) takes directly.
    ///
    /// # Panics
    ///
    /// On a fed table's source: its rows have no cell a key
    /// ([`Source::row_of`] reads a shown one).
    #[must_use]
    pub const fn at(self, key: RowKey) -> LensAt<S, Local<R>> {
        match self.rows {
            Rows::Keyed(row) => LensAt::new(self.table.state(), row, key),
            Rows::Fed(_) => {
                panic!("Source::at on a fed table: read a shown row with Source::row_of")
            }
        }
    }

    /// The cursor's row on a fed table, as a [`LensAt`] any `of(..)` widget
    /// takes (a detail pane's `Label::of`): the cell the source keeps it in
    /// ([`FedSource::with_cursor_cell`]), the same cell wherever the row's
    /// slot is, so a reader repaints when the row or the cursor changes and
    /// never rebuilds for it. The blank row while no slot shows the
    /// cursor's row (see [`FedSource::with_cursor_cell`]).
    ///
    /// # Panics
    ///
    /// On an app-ordered table's source (its rows have a cell a key:
    /// [`Source::at`]), or a fed source that keeps no cursor cell.
    #[must_use]
    pub fn cursor_row(self) -> LensAt<S, Local<R>> {
        match self.rows {
            Rows::Fed(fed) => match fed.cursor_cell() {
                Some((at, cell)) => LensAt::new(self.table.state(), cell, at),
                None => panic!(
                    "Source::cursor_row on a fed source with no cursor cell (FedSource::with_cursor_cell)"
                ),
            },
            Rows::Keyed(_) => {
                panic!("Source::cursor_row on an app-ordered table: read a row with Source::at")
            }
        }
    }

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).select(marks, key, band))`.
    pub fn select(self, lease: &mut Lease<'_>, key: Option<RowKey>, band: u8) -> Shown {
        let mut shown = Shown::No;
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            shown = table.get_mut(s).select_picking(marks, key, band);
            self.settle(s, marks);
        });
        shown
    }

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).nav(marks, verb))`.
    pub fn nav(self, lease: &mut Lease<'_>, verb: Nav) -> NavOutcome {
        let mut outcome = NavOutcome::Empty;
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            outcome = table.get_mut(s).nav_picking(marks, verb);
            self.settle(s, marks);
        });
        outcome
    }

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).reveal(marks, key))`.
    pub fn reveal(self, lease: &mut Lease<'_>, key: RowKey) -> Shown {
        let mut shown = Shown::No;
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            shown = table.get_mut(s).reveal_at(marks, key);
            self.settle(s, marks);
        });
        shown
    }

    /// Sugar for `lease.update(state, |s, marks| table.get_mut(s).set_pivot(marks, pivot))`.
    pub fn set_pivot(self, lease: &mut Lease<'_>, pivot: Pivot) {
        let table = self.table;
        lease.update(table.state(), |s, marks| {
            table.get_mut(s).set_pivot(marks, pivot);
            self.settle(s, marks);
        });
    }
}

/// Crate-private [`ScrollAt`] adapter projecting `TableState`'s nested
/// [`ListState`] through a [`Source`]'s lens. Its moves realize the rows
/// they bring in beside the model, and settle a fed table's.
pub(crate) struct TableScroll<S, R>(pub(crate) Source<S, R>);

impl<S, R> Clone for TableScroll<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for TableScroll<S, R> {}

impl<S, R> PartialEq for TableScroll<S, R> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<S, R> Eq for TableScroll<S, R> {}

impl<S: State, R: 'static> ScrollAt for TableScroll<S, R> {
    type S = S;
    type Model = ListState;

    #[inline]
    fn state(self) -> StateId<Self::S> {
        self.0.table.state()
    }

    #[inline]
    fn get(self, state: &Self::S) -> &ListState {
        self.0.table.get(state).list_ref()
    }

    #[inline]
    fn get_mut(self, state: &mut Self::S) -> &mut ListState {
        &mut self.0.table.get_mut(state).list
    }

    fn scroll_by(
        self,
        root: &mut Self::S,
        marks: &mut Marks,
        axes: ScrollAxes,
        d: [f32; 2],
    ) -> [f32; 2] {
        let moved = self.0.table.get_mut(root).scroll_rows_by(marks, axes, d);
        self.0.settle(root, marks);
        moved
    }

    fn set_fraction(self, root: &mut Self::S, marks: &mut Marks, axis: Axis, f: f64) {
        self.0.table.get_mut(root).rows_to_fraction(marks, axis, f);
        self.0.settle(root, marks);
    }

    fn place(self, root: &mut Self::S, marks: &mut Marks, placed: Placed) {
        self.0.table.get_mut(root).placed_at(marks, placed);
        self.0.settle(root, marks);
    }
}

/// The y of the row at position `pos` within `Rows`, which places its rows
/// from position `base` at the snapped `pitch`: every slot is one snapped
/// pitch tall, so the rows tile the device grid.
#[inline]
#[must_use]
pub(crate) fn pos_y(pos: u32, base: u32, pitch: f32) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "pos - base < BODY_ROWS, exact in f32"
    )]
    let rows = pos.saturating_sub(base) as f32;
    rows * pitch
}
