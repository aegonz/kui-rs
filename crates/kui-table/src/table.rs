//! [`Table`] and its six-node painted tree: `Table` -> `Head` + `Scroll` ->
//! `Rows` -> `Selection` + `Hover` + `SlotRow × n`, and with
//! [`Table::totals`] a `Totals` row after the `Scroll`.

use std::cell::{Cell as StdCell, RefCell};
use std::fmt;
use std::marker::PhantomData;

use kui_core::input::{
    Button as PointerButton, Command, CursorIcon, Event, Handled, Key, Modifiers, NamedKey, Point,
    Stamp, WheelPhase,
};
use kui_core::layout::{Align, Align2, Axis, Constraints, Size};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Body, BuildCx, CursorCx, EventCx, Lease, Lens, MeasureCx, PLACE, PaintCx, PlaceCx, Rd, State,
    lane,
};
use kui_data::{Dir, SortSpec};

use crate::select::{Selected, Selection};
use kui_records::KindId;
use kui_text::StyleId;
use kui_widgets::feel::Position;
use kui_widgets::list::{BODY_ROWS, snap_pitch};
use kui_widgets::{
    Finish, Glyph, IconSize, Lay, Part, PartDraw, ScrollAt, ScrollAxes, State as WidgetState, Ui,
    Widget, WidgetInput, WidgetProps, paint_icon, paint_part,
};

use crate::fed::FedSource;
use crate::kinds;
use crate::panes::{TableXScroll, XPortNode};
use crate::state::{
    By, Cell, CellFn, Col, Cursor, FREE, Gesture, InkFn, Level, NO_KEY, Nav, NavKeys, NavOutcome,
    Picked, Resized, RowAct, RowAction, RowHit, RowKey, SlotRect, Source, TableAction, TableScroll,
    TableState, TextsFn, Totals, pos_y,
};
use crate::tokens::{Role, role_token};
use crate::tracks::{
    CELL_PAD_X, COL_IDS, ColTrack, DASH, Gutter, LineFit, MAX_ACTIONS, MAX_CHARS, MAX_COLS,
    MIN_COL_W, Pane, TrackCache, all_cols_mask, compute_tracks_masked, mark_text, pinned_fit,
    port_width, preshape_words, select_col_mask,
};

type TableMarker<S, R, P, A, RA, SE> = PhantomData<fn(&S, &R, P, A, RA, SE)>;
type TableBodyMarker<S, R, P, A, RA, SO, SE, RZ> = PhantomData<fn(&S, &R, P, A, RA, SO, SE, RZ)>;

/// A reactive painted table with fixed columns, priority tiers, a sticky
/// header, a nested scroll state, a table-owned hover/action node, and pooled
/// per-slot nodes.
pub struct Table<
    S,
    R,
    OnPick = (),
    OnAct = (),
    OnRowAct = (),
    OnSort = (),
    OnSelect = (),
    OnResize = (),
> {
    cols: &'static [Col],
    source: Source<S, R>,
    cell: CellFn<R>,
    ink: InkFn<S, R>,
    words: &'static [&'static str],
    texts: TextsFn<S>,
    actions: &'static [RowAction],
    empty_text: &'static str,
    figures: StyleId,
    text: StyleId,
    scrollbar: bool,
    alerts: bool,
    keys: NavKeys,
    enter: bool,
    head_height: Option<f32>,
    on_pick: OnPick,
    on_activate: OnAct,
    on_action: OnRowAct,
    on_sort: OnSort,
    on_select: OnSelect,
    on_resize: OnResize,
    resizable: bool,
    totals: Option<Totals>,
    pinned: u8,
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SO: Copy, SE: Copy, RZ: Copy> Clone
    for Table<S, R, P, A, RA, SO, SE, RZ>
{
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SO: Copy, SE: Copy, RZ: Copy> Copy
    for Table<S, R, P, A, RA, SO, SE, RZ>
{
}

impl<S, R, P: PartialEq, A: PartialEq, RA: PartialEq, SO: PartialEq, SE: PartialEq, RZ: PartialEq>
    PartialEq for Table<S, R, P, A, RA, SO, SE, RZ>
{
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.source == other.source
            && std::ptr::fn_addr_eq(self.cell, other.cell)
            && std::ptr::fn_addr_eq(self.ink, other.ink)
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && std::ptr::fn_addr_eq(self.texts, other.texts)
            && (std::ptr::eq(self.actions, other.actions) || self.actions == other.actions)
            && self.empty_text == other.empty_text
            && self.figures == other.figures
            && self.text == other.text
            && self.scrollbar == other.scrollbar
            && self.alerts == other.alerts
            && self.keys == other.keys
            && self.enter == other.enter
            && self.head_height.map(f32::to_bits) == other.head_height.map(f32::to_bits)
            && self.on_pick == other.on_pick
            && self.on_select == other.on_select
            && self.on_activate == other.on_activate
            && self.on_action == other.on_action
            && self.on_sort == other.on_sort
            && self.on_resize == other.on_resize
            && self.resizable == other.resizable
            && self.totals == other.totals
            && self.pinned == other.pinned
    }
}

impl<S, R, P, A, RA, SO, SE, RZ> fmt::Debug for Table<S, R, P, A, RA, SO, SE, RZ> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Table")
            .field("cols", &self.cols.len())
            .field("source", &self.source)
            .field("words", &self.words.len())
            .field("actions", &self.actions.len())
            .field("empty_text", &self.empty_text)
            .field("figures", &self.figures)
            .field("text", &self.text)
            .field("scrollbar", &self.scrollbar)
            .field("alerts", &self.alerts)
            .field("keys", &self.keys)
            .field("enter", &self.enter)
            .field("head_height", &self.head_height)
            .field("resizable", &self.resizable)
            .field("totals", &self.totals)
            .field("pinned", &self.pinned)
            .finish_non_exhaustive()
    }
}

impl<S, R> Table<S, R> {
    /// Construct a table over fixed `cols`, reading rows from `source`,
    /// formatting cells with `cell`, and classifying row ink with `ink`.
    ///
    /// Both text styles default to `StyleId::at(0)`, the window's first
    /// declared style: name the table's own with [`Self::styles`].
    ///
    /// # Panics
    ///
    /// If `cols` holds more than 32 columns, if a column's
    /// [`Col::chars`] is over 48, or if two columns share an id
    /// ([`Col::id`], which their widths are kept by), in every build (at
    /// compile time when the table is built in a constant).
    #[must_use]
    pub const fn new(
        cols: &'static [Col],
        source: Source<S, R>,
        cell: CellFn<R>,
        ink: InkFn<S, R>,
    ) -> Self {
        assert!(
            cols.len() <= MAX_COLS,
            "kui-table supports at most 32 columns"
        );
        // The ids seen so far, a bit each.
        let mut ids = [0_u64; 4];
        let mut idx = 0;
        while idx < cols.len() {
            assert!(
                cols[idx].chars <= MAX_CHARS,
                "kui-table supports at most 48 characters a column (Col::chars)"
            );
            let id = cols[idx].id;
            let (word, bit) = ((id >> 6) as usize, 1_u64 << (id & 63));
            assert!(
                ids[word] & bit == 0,
                "two of a table's columns share an id (Col::id)"
            );
            ids[word] |= bit;
            idx += 1;
        }
        Self {
            cols,
            source,
            cell,
            ink,
            words: &[],
            texts: no_texts::<S>,
            actions: &[],
            empty_text: "",
            figures: StyleId::at(0),
            text: StyleId::at(0),
            scrollbar: true,
            alerts: false,
            keys: NavKeys::NONE,
            enter: false,
            head_height: None,
            on_pick: (),
            on_activate: (),
            on_action: (),
            on_sort: (),
            on_select: (),
            on_resize: (),
            resizable: false,
            totals: None,
            pinned: 0,
        }
    }
}

impl<S, R> Table<S, R> {
    /// A worker-ordered table over fixed `cols`: [`Self::new`] with the
    /// state `table` names (a [`TableState::fed`]) and the rows of `fed`
    /// ([`FedSource`]), which live in a row table and show through the
    /// app's slot cells.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    #[must_use]
    pub const fn fed(
        cols: &'static [Col],
        table: Lens<S, TableState>,
        fed: &'static FedSource<S, R>,
        cell: CellFn<R>,
        ink: InkFn<S, R>,
    ) -> Self {
        Self::new(cols, Source::fed(table, fed), cell, ink)
    }
}

impl<S, R, P, A, RA, SO, SE, RZ> Table<S, R, P, A, RA, SO, SE, RZ> {
    /// Static word table indexed by [`Cell::Word`], pre-shaped at mount.
    #[must_use]
    pub const fn words(mut self, words: &'static [&'static str]) -> Self {
        self.words = words;
        self
    }

    /// The texts [`Cell::Ref`] names, by id, in a row's cells and in a head
    /// cell: a fn such as
    /// `|state, id| state.texts.get(id as usize).map_or("", String::as_str)`.
    /// Resolved in Paint, where the slot reads its row, and read untracked:
    /// the text behind an id must not change while a row shows it (nothing
    /// repaints), so a new text takes a new id. An id it does not know
    /// draws `""`. The fn is compared by address, as [`crate::Source`]'s are: a
    /// closure given in two places can compare unequal and rebuild the
    /// table. The default knows none.
    #[must_use]
    pub const fn texts(mut self, texts: TextsFn<S>) -> Self {
        self.texts = texts;
        self
    }

    /// Trailing in-row action keys (`Part::MICRO_KEY` / `Part::SEGMENT_GROUP_IN_ROW`).
    ///
    /// Every live row draws its keys' labels as flat ink; the key recipes
    /// (fill, rim, pressed look) are drawn on the hovered row only, never on
    /// the selected one, so a tick of the selected row repaints no recipe.
    ///
    /// # Panics
    ///
    /// Panics if `actions` holds more than 8 keys (where the table is built,
    /// at compile time in a `const` context).
    #[must_use]
    pub const fn row_actions(mut self, actions: &'static [RowAction]) -> Self {
        assert!(
            actions.len() <= MAX_ACTIONS,
            "kui-table supports at most 8 row actions (Table::row_actions)"
        );
        self.actions = actions;
        self
    }

    /// Empty-table line displayed when live row count is `0`.
    #[must_use]
    pub const fn empty(mut self, text: &'static str) -> Self {
        self.empty_text = text;
        self
    }

    /// Declared text styles for numeric figures (`figures`) and labels/words/text
    /// (`text`).
    ///
    /// `text` must be single-line (`max_lines(1)`): a row draws one line, so
    /// a wrapping style would draw over the next row. `figures` must be
    /// numeric ([`kui_text::TextShaping::Numeric`]), single-line and
    /// undecorated, so a tick draws its figures from the numeric table
    /// without shaping or allocating in Paint. A debug build stops at the
    /// first Measure when either does not hold.
    #[must_use]
    pub const fn styles(mut self, figures: StyleId, text: StyleId) -> Self {
        self.figures = figures;
        self.text = text;
        self
    }

    /// Show or hide the foreground scrollbar overlay (default `true`).
    ///
    /// With the scrollbar, the rows keep a right gutter clear of it (the
    /// bar's inset and thickness and a 4-point gap): the action keys and the
    /// last column end left of the bar, and a press on the shown bar reaches
    /// no row.
    #[must_use]
    pub const fn scrollbar(mut self, show: bool) -> Self {
        self.scrollbar = show;
        self
    }

    /// Opt in to row alert wakes (`NodeFlags::WAKES` on slot nodes, default `false`).
    ///
    /// The flag is fixed when a slot mounts, so changing it on a mounted
    /// table remounts every slot (one Build, Measure and Paint each).
    #[must_use]
    pub const fn alerts(mut self, enabled: bool) -> Self {
        self.alerts = enabled;
        self
    }

    /// Navigation keys consumed while this table holds keyboard focus.
    /// With any, a pointer press of any button on the table takes the
    /// focus ([`NodeFlags::CLICK_FOCUS`]), from a focused entry field too
    /// (a secondary click on plain space keeps the field's focus; one on
    /// the table does not). The default [`NavKeys::NONE`] is not
    /// focusable: a click never focuses it, and a primary click clears a
    /// focused entry field's focus as one on empty space does
    /// ([`NodeFlags::BLUR_OUTSIDE`]).
    ///
    /// While a filter hides the cursor's row, a key moves on from where that
    /// stood: to the nearest row on its side that stayed.
    #[must_use]
    pub const fn keys(mut self, keys: NavKeys) -> Self {
        self.keys = keys;
        self
    }

    /// Whether `Enter` activates the selected row while this table holds
    /// keyboard focus (default `false`, so `Enter` bubbles to confirm/hotkeys).
    ///
    /// When enabled, the table takes every unmodified `Enter` (repeats
    /// included, which fire nothing), so the window's confirm key never sees
    /// it. It fires [`Self::on_activate`] with `col: 0` only when the cursor's
    /// row is the one its slot last painted, and not as [`Level::Blank`];
    /// otherwise (no row shown, a blank row, a row not painted yet, a second
    /// band's row, which this table does not paint) it fires nothing.
    #[must_use]
    pub const fn enter(mut self, enabled: bool) -> Self {
        self.enter = enabled;
        self
    }

    /// Override the sticky header's logical height (defaults to `row_h`).
    #[must_use]
    pub const fn head_height(mut self, height: f32) -> Self {
        self.head_height = Some(height);
        self
    }

    /// Action fired when the table itself changes the selection (pointer or
    /// key). It fires on a change only: a press on the row that is already
    /// selected fires nothing (an app that acts on every press reads
    /// [`Self::on_activate`] or its row actions instead). A press binds the
    /// row on glass, the one its slot last painted, even when a `set_rows`
    /// or a scroll since the last frame moved it (design 1.5 §3.5); a press
    /// on a row since removed selects nothing.
    #[must_use]
    pub fn on_pick<P2: TableAction<Picked>>(
        self,
        on_pick: P2,
    ) -> Table<S, R, P2, A, RA, SO, SE, RZ> {
        Table {
            cols: self.cols,
            source: self.source,
            cell: self.cell,
            ink: self.ink,
            words: self.words,
            texts: self.texts,
            actions: self.actions,
            empty_text: self.empty_text,
            figures: self.figures,
            text: self.text,
            scrollbar: self.scrollbar,
            alerts: self.alerts,
            keys: self.keys,
            enter: self.enter,
            head_height: self.head_height,
            on_pick,
            on_activate: self.on_activate,
            on_action: self.on_action,
            on_sort: self.on_sort,
            on_select: self.on_select,
            on_resize: self.on_resize,
            resizable: self.resizable,
            totals: self.totals,
            pinned: self.pinned,
        }
    }

    /// Action fired on a same-key double click (`RowHit` carries the down's stamp).
    ///
    /// A click fires only when its down and its up land on one slot: a row
    /// inserted above between them moves the pressed row to another slot
    /// (the insert anchor keeps it under the pointer) and that press fires
    /// nothing, here or in [`Self::on_action`].
    #[must_use]
    pub fn on_activate<A2: TableAction<RowHit>>(
        self,
        on_activate: A2,
    ) -> Table<S, R, P, A2, RA, SO, SE, RZ> {
        Table {
            cols: self.cols,
            source: self.source,
            cell: self.cell,
            ink: self.ink,
            words: self.words,
            texts: self.texts,
            actions: self.actions,
            empty_text: self.empty_text,
            figures: self.figures,
            text: self.text,
            scrollbar: self.scrollbar,
            alerts: self.alerts,
            keys: self.keys,
            enter: self.enter,
            head_height: self.head_height,
            on_pick: self.on_pick,
            on_activate,
            on_action: self.on_action,
            on_sort: self.on_sort,
            on_select: self.on_select,
            on_resize: self.on_resize,
            resizable: self.resizable,
            totals: self.totals,
            pinned: self.pinned,
        }
    }

    /// Action fired when an in-row action key is clicked (`RowAct` carries the
    /// down's stamp).
    #[must_use]
    pub fn on_action<RA2: TableAction<RowAct>>(
        self,
        on_action: RA2,
    ) -> Table<S, R, P, A, RA2, SO, SE, RZ> {
        Table {
            cols: self.cols,
            source: self.source,
            cell: self.cell,
            ink: self.ink,
            words: self.words,
            texts: self.texts,
            actions: self.actions,
            empty_text: self.empty_text,
            figures: self.figures,
            text: self.text,
            scrollbar: self.scrollbar,
            alerts: self.alerts,
            keys: self.keys,
            enter: self.enter,
            head_height: self.head_height,
            on_pick: self.on_pick,
            on_activate: self.on_activate,
            on_action,
            on_sort: self.on_sort,
            on_select: self.on_select,
            on_resize: self.on_resize,
            resizable: self.resizable,
            totals: self.totals,
            pinned: self.pinned,
        }
    }

    /// Action fired when a click on a column's head asks to sort by it: by
    /// that column, the least first, or, on the column the head marks,
    /// the other way. The table orders nothing itself. A fed table's
    /// action asks the worker ([`kui_data::Worker::sort_by`]), and the
    /// head marks the order once the publication that shows it applies;
    /// an app-ordered table's re-orders its rows ([`TableState::set_rows`])
    /// and names the order with [`TableState::set_sort`]. With it, each
    /// title keeps room beside it for the mark
    /// ([`kui_widgets::Glyph::SortUp`] or [`kui_widgets::Glyph::SortDown`],
    /// in the feel's icons): before a right-aligned title, after the
    /// others. A look with no icon roles, or a font library with no icon
    /// set, keeps the room and draws no mark. Without it, the head marks
    /// nothing. Each click fires it, so a double click turns the order
    /// twice, as list heads do on macOS.
    #[must_use]
    pub fn on_sort<SO2: TableAction<SortSpec>>(
        self,
        on_sort: SO2,
    ) -> Table<S, R, P, A, RA, SO2, SE, RZ> {
        Table {
            cols: self.cols,
            source: self.source,
            cell: self.cell,
            ink: self.ink,
            words: self.words,
            texts: self.texts,
            actions: self.actions,
            empty_text: self.empty_text,
            figures: self.figures,
            text: self.text,
            scrollbar: self.scrollbar,
            alerts: self.alerts,
            keys: self.keys,
            enter: self.enter,
            head_height: self.head_height,
            on_pick: self.on_pick,
            on_activate: self.on_activate,
            on_action: self.on_action,
            on_sort,
            on_select: self.on_select,
            on_resize: self.on_resize,
            resizable: self.resizable,
            totals: self.totals,
            pinned: self.pinned,
        }
    }

    /// Fired after a change the table makes to a multi-select table's
    /// selected rows ([`TableState::multi_select`]): a click, a
    /// Command-click, a Shift-click, and on a table that takes keys
    /// ([`Self::keys`]) an arrow (its row alone), Shift and an arrow, or
    /// Command-A (or the Edit menu's Select All). Read
    /// the rows with [`TableState::selected`]. Writers
    /// ([`TableState::set_selected`], [`TableState::select`] and the like)
    /// do not fire it, as [`TableState::select`] fires no [`Self::on_pick`]:
    /// the app made the write. A single-select
    /// table never fires it.
    #[must_use]
    pub fn on_select<SE2: TableAction<Selected>>(
        self,
        on_select: SE2,
    ) -> Table<S, R, P, A, RA, SO, SE2, RZ> {
        Table {
            cols: self.cols,
            source: self.source,
            cell: self.cell,
            ink: self.ink,
            words: self.words,
            texts: self.texts,
            actions: self.actions,
            empty_text: self.empty_text,
            figures: self.figures,
            text: self.text,
            scrollbar: self.scrollbar,
            alerts: self.alerts,
            keys: self.keys,
            enter: self.enter,
            head_height: self.head_height,
            on_pick: self.on_pick,
            on_activate: self.on_activate,
            on_action: self.on_action,
            on_sort: self.on_sort,
            on_select,
            on_resize: self.on_resize,
            resizable: self.resizable,
            totals: self.totals,
            pinned: self.pinned,
        }
    }

    /// Fired once when a resize drag on the head ([`Self::resizable`])
    /// ends with the pointer's up and its moves have left its column at a
    /// width other than the one it began with: the column's [`Col::id`]
    /// and the width the drag gave it, for the app's settings. A drag
    /// always reports `Some` width. A frame of the drag fires nothing. A
    /// drag that ends where it began, a press on an edge that moves
    /// nothing, a drag the system takes back (a cancel, which puts the
    /// width back), a click on a title and the app's own writes
    /// ([`TableState::set_column_width`]), also those made while the
    /// button is down, fire nothing. The width reported is the one the
    /// drag's last move wrote, even when the app wrote the column's width
    /// after that move (the column then has the app's). A drag keeps its
    /// column by id: if the app's columns change during it, it goes on
    /// resizing that column, and fires for it. Without [`Self::resizable`]
    /// it never fires.
    ///
    /// A table unmounted during a drag sends no word (no up reaches a head
    /// that is gone), and the column keeps the width the drag gave it: an
    /// app that must not miss one reads [`TableState::column_widths`] when
    /// it saves its settings.
    #[must_use]
    pub fn on_resize<RZ2: TableAction<Resized>>(
        self,
        on_resize: RZ2,
    ) -> Table<S, R, P, A, RA, SO, SE, RZ2> {
        Table {
            cols: self.cols,
            source: self.source,
            cell: self.cell,
            ink: self.ink,
            words: self.words,
            texts: self.texts,
            actions: self.actions,
            empty_text: self.empty_text,
            figures: self.figures,
            text: self.text,
            scrollbar: self.scrollbar,
            alerts: self.alerts,
            keys: self.keys,
            enter: self.enter,
            head_height: self.head_height,
            on_pick: self.on_pick,
            on_activate: self.on_activate,
            on_action: self.on_action,
            on_sort: self.on_sort,
            on_select: self.on_select,
            on_resize,
            resizable: self.resizable,
            totals: self.totals,
            pinned: self.pinned,
        }
    }

    /// Whether a drag on a column head's right edge resizes the column
    /// (default `false`). The pointer shows the system's column-resize
    /// cursor within 3 points of the edge; the drag writes the column's
    /// width by its [`Col::id`] ([`TableState::column_width`]) in whole
    /// points, at least the head's least and at most what still fits before
    /// the action keys, so a drag never hides a column; one that ends where
    /// it began leaves the width as it was. [`Self::on_resize`] hears when
    /// a drag ends. Each frame of it builds nothing (but the one in which
    /// a drag splits a table that pins a column, [`Self::pinned`]) and lays
    /// out the table, its head, its rows and the realized slots only. A
    /// text that fits keeps its one shape at any width; one a new width
    /// cuts (a title, a word, a text cell too long for its column) is
    /// shaped again, so a drag frame that cuts texts at widths not seen
    /// before allocates.
    #[must_use]
    pub const fn resizable(mut self, on: bool) -> Self {
        self.resizable = on;
        self
    }

    /// A totals row pinned under the rows, outside their scroll, one row
    /// tall: [`Totals::label`] in the first column shown, and in each of
    /// the others the cell [`Totals::cell`] makes from the sums
    /// ([`TableState::totals`]), drawn as a row's cells are (aligned by
    /// column, figures in the figures style, the overflow mark for one
    /// that does not fit). It lays its columns out as the head and the
    /// rows do, so a resize moves all three together.
    ///
    /// It repaints when a sum or a column's width changes, and for nothing
    /// else: a tick, a scroll or a re-sort that leaves the sums repaints
    /// nothing in it. A fed table's sums come from its worker's
    /// publications ([`kui_data::RowSpec::totals`], over the rows its
    /// query keeps), and lag the values its rows show by up to one
    /// publication. An app-ordered table writes its own
    /// ([`TableState::set_totals`]). Without it the table mounts no totals
    /// row.
    #[must_use]
    pub const fn totals(mut self, totals: Totals) -> Self {
        self.totals = Some(totals);
        self
    }

    /// Pin the first `columns` columns (`0` or `1`; default `0`): with
    /// `1`, the first column stays where it is and the others scroll
    /// sideways under it, by a sideways wheel or
    /// [`TableState::set_sideways`], while they overflow the table. The
    /// table then hides no column for its width: the priority tiers
    /// ([`Col::priority`]) are off, and a resize drag widens a column past
    /// the table's width (the first one as far as leaves a narrow column's
    /// room beside it). There is no sideways scroll without a pinned
    /// column yet, and no scrollbar for it.
    ///
    /// While the columns fit, the table is as one without it: one node a
    /// row, a tick repaints one. Once they overflow (a narrower table, a
    /// wider column), each row is two nodes: the first column with the
    /// stale mark, the alert fill and the action keys at a fixed x, and the
    /// others in a sideways port, which the head and the totals row share.
    /// A tick then repaints both halves of its row; a sideways scroll moves
    /// three ports and repaints nothing. The table changes between the two
    /// once a crossing (2 points short of fitting before it goes back). A
    /// resize drag that takes a whole table's columns past its width splits
    /// it as they overflow, so none is pushed under the action keys; a
    /// split table stays split through a drag until the pointer goes up.
    /// Going back to whole scrolls back to the start. A split table that
    /// unmounts and mounts again split shows the offset it had.
    ///
    /// Each half of a row takes its own presses: a press binds the row
    /// either way, but a double click whose two clicks land on different
    /// halves does not activate it.
    ///
    /// # Panics
    ///
    /// If `columns` is over `1` (at compile time when the table is built
    /// in a constant).
    #[must_use]
    pub const fn pinned(mut self, columns: u8) -> Self {
        assert!(
            columns <= 1,
            "kui-table pins at most 1 column (Table::pinned)"
        );
        self.pinned = columns;
        self
    }

    #[must_use]
    const fn effective_head_h(&self, row_h: f32) -> f32 {
        match self.head_height {
            Some(h) if h.is_finite() && h >= 0.0 => h,
            _ => row_h,
        }
    }
}

impl<S, R, P, A, RA, SO, SE, RZ> Widget for Table<S, R, P, A, RA, SO, SE, RZ>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
    SO: TableAction<SortSpec>,
    RZ: TableAction<Resized>,
{
    type Body = TableBody<S, R, P, A, RA, SO, SE, RZ>;

    fn spec(&self) -> MountSpec {
        // A pinned table's `SCROLLS_X` is its Build's, set while it is
        // split ([`TableBody`]'s Build).
        let mut flags = NodeFlags::POINTER | NodeFlags::SCROLLS_Y;
        if !self.keys.is_empty() {
            // A press on the table takes the focus, as on an entry field.
            flags |= NodeFlags::FOCUSABLE | NodeFlags::KEYS | NodeFlags::CLICK_FOCUS;
        }
        MountSpec {
            flags,
            ..MountSpec::new(kinds::TABLE)
        }
    }

    fn make() -> TableBody<S, R, P, A, RA, SO, SE, RZ> {
        TableBody {
            built_mask: StdCell::new(0),
            desired_mask: StdCell::new(0),
            cols_len: StdCell::new(usize::MAX),
            held_keys: 0,
            rows_node: None,
            split: Split::whole(),
            wheel: WheelLock::OPEN,
            held_for: None,
            unplaced: false,
            _marker: PhantomData,
        }
    }
}

#[derive(Clone, Copy)]
enum TableKeyAction {
    Nav(Nav),
    Enter,
}

#[inline]
const fn table_key_bit(key: Key) -> Option<u16> {
    match key {
        Key::Named(NamedKey::ArrowUp) => Some(1 << 0),
        Key::Named(NamedKey::ArrowDown) => Some(1 << 1),
        Key::Named(NamedKey::PageUp) => Some(1 << 2),
        Key::Named(NamedKey::PageDown) => Some(1 << 3),
        Key::Named(NamedKey::Home) => Some(1 << 4),
        Key::Named(NamedKey::End) => Some(1 << 5),
        Key::Named(NamedKey::ArrowLeft) => Some(1 << 6),
        Key::Named(NamedKey::ArrowRight) => Some(1 << 7),
        Key::Named(NamedKey::Enter) => Some(1 << 8),
        _ => None,
    }
}

#[inline]
const fn match_table_key(keys: NavKeys, enter: bool, key: Key) -> Option<(u16, TableKeyAction)> {
    match key {
        Key::Named(NamedKey::ArrowUp) if keys.contains(NavKeys::ARROWS) => {
            Some((1 << 0, TableKeyAction::Nav(Nav::Up)))
        }
        Key::Named(NamedKey::ArrowDown) if keys.contains(NavKeys::ARROWS) => {
            Some((1 << 1, TableKeyAction::Nav(Nav::Down)))
        }
        Key::Named(NamedKey::PageUp) if keys.contains(NavKeys::PAGE) => {
            Some((1 << 2, TableKeyAction::Nav(Nav::PageUp)))
        }
        Key::Named(NamedKey::PageDown) if keys.contains(NavKeys::PAGE) => {
            Some((1 << 3, TableKeyAction::Nav(Nav::PageDown)))
        }
        Key::Named(NamedKey::Home) if keys.contains(NavKeys::HOME_END) => {
            Some((1 << 4, TableKeyAction::Nav(Nav::Home)))
        }
        Key::Named(NamedKey::End) if keys.contains(NavKeys::HOME_END) => {
            Some((1 << 5, TableKeyAction::Nav(Nav::End)))
        }
        Key::Named(NamedKey::ArrowLeft) if keys.contains(NavKeys::SIDE) => {
            Some((1 << 6, TableKeyAction::Nav(Nav::Left)))
        }
        Key::Named(NamedKey::ArrowRight) if keys.contains(NavKeys::SIDE) => {
            Some((1 << 7, TableKeyAction::Nav(Nav::Right)))
        }
        Key::Named(NamedKey::Enter) if enter && !keys.is_empty() => {
            Some((1 << 8, TableKeyAction::Enter))
        }
        _ => None,
    }
}

/// Body of [`Table`]: mounts `Head` and `Scroll(TableState.scroll)` -> `Rows`,
/// and with [`Table::totals`] the totals row after them.
///
/// `Measure` never reads `TableState.count` or any row: under bounded
/// constraints it fills the box, under unbounded height it takes the constant
/// `head_h + slots * row_h` (and a row for the totals), and when the
/// available width crosses a column priority tier it calls
/// [`MeasureCx::request_build`] once to update the active column bitmask
/// without rebuilding on resizes inside the same tier.
pub struct TableBody<S, R, P = (), A = (), RA = (), SO = (), SE = (), RZ = ()> {
    built_mask: StdCell<u32>,
    desired_mask: StdCell<u32>,
    cols_len: StdCell<usize>,
    held_keys: u16,
    /// The `Rows` node, as the last Build mounted it.
    rows_node: Option<NodeId>,
    /// A pinned table's shape: whole, or split into panes.
    split: Split,
    /// The axis of the wheel sequence a pinned table moves along.
    wheel: WheelLock,
    /// The table state whose resize hold the last Build cleared: none
    /// before the first.
    held_for: Option<Lens<S, TableState>>,
    /// Whether this body has yet to place that state: a table that comes
    /// out whole then drops the sideways scroll the state's last panes left.
    unplaced: bool,
    _marker: TableBodyMarker<S, R, P, A, RA, SO, SE, RZ>,
}

/// A pinned table's shape ([`Table::pinned`]): split into panes while its
/// columns overflow it, else whole.
struct Split {
    /// Whether the last Build split the table.
    built: StdCell<bool>,
    /// Whether the last Measure asked for a split.
    desired: StdCell<bool>,
    /// Whether the last Measure of the state shown laid out the shape it
    /// wants: not before its first, nor when the Build it asked for was
    /// refused, which leaves the change to the next frame. (A granted one's
    /// Measure writes it.) A table that pins nothing has one shape, whole.
    settled: StdCell<bool>,
    /// The pinned column's box width, as the last Measure laid it out:
    /// where Place puts the head's and the totals row's ports.
    pinned_w: StdCell<f32>,
    /// The head's and the totals row's ports, as the last Build mounted
    /// them (none while whole).
    head_port: Option<NodeId>,
    totals_port: Option<NodeId>,
}

impl Split {
    const fn whole() -> Self {
        Self {
            built: StdCell::new(false),
            desired: StdCell::new(false),
            settled: StdCell::new(false),
            pinned_w: StdCell::new(0.0),
            head_port: None,
            totals_port: None,
        }
    }
}

/// How far short of fitting the columns must come before a split table
/// goes back to whole, in points: a width that wavers about the edge
/// does not rebuild each frame.
const SPLIT_HYSTERESIS: f32 = 2.0;

/// Whether a pinned table's columns, `total` points with the action rail,
/// call for a split in a table `width` wide, `split` now. It splits past
/// the half point a whole row's last column may run over its room (as
/// [`compute_tracks_masked`] allows), and goes back once the columns fit
/// with [`SPLIT_HYSTERESIS`] to spare.
fn wants_split(split: bool, total: f32, width: f32) -> bool {
    if split {
        total > width - SPLIT_HYSTERESIS
    } else {
        total > width + 0.5
    }
}

/// The axis a wheel sequence moves a pinned table along: picked by its
/// first wheel that moves (which dispatch cuts to its dominant axis), and
/// kept for the rest, which come whole (both axes) to the node that took
/// it. Momentum after the fingers lift is the same sequence.
#[derive(Clone, Copy, Debug)]
struct WheelLock {
    axis: Option<Axis>,
    lifted: bool,
}

impl WheelLock {
    const OPEN: Self = Self {
        axis: None,
        lifted: false,
    };
}

/// The axis `delta` moves most along: the vertical on a tie, as dispatch
/// cuts a wheel; `None` for one that moves neither way.
fn dominant(delta: Point) -> Option<Axis> {
    let dx = if delta.x.is_finite() {
        delta.x.abs()
    } else {
        0.0
    };
    let dy = if delta.y.is_finite() {
        delta.y.abs()
    } else {
        0.0
    };
    if dx > dy {
        Some(Axis::Row)
    } else if dy > 0.0 {
        Some(Axis::Column)
    } else {
        None
    }
}

impl<S, R, P, A, RA, SO, SE, RZ> TableBody<S, R, P, A, RA, SO, SE, RZ> {
    /// Active column bitmask built for the table's current width tier (for
    /// tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn active_cols_mask(&self) -> u32 {
        self.built_mask.get()
    }

    /// Whether the last Build split a pinned table into panes (for
    /// tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn is_split(&self) -> bool {
        self.split.built.get()
    }
}

impl<S, R, P, A, RA, SO, SE, RZ> TableBody<S, R, P, A, RA, SO, SE, RZ>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
    SO: TableAction<SortSpec>,
    RZ: TableAction<Resized>,
{
    /// Whether `Enter` may activate `key` in slot `slot`: the slot's last
    /// Paint drew `key`'s row, and not as [`Level::Blank`]. Read from the
    /// slot's body (one lookup per body, on `Enter` only). Anything it cannot
    /// confirm (a slot not painted since its row changed, a second band's
    /// row, which a slot does not paint) fires nothing.
    fn painted_live(&self, cx: &mut EventCx<'_>, slot: u16, key: RowKey) -> bool {
        let lease = cx.lease();
        self.rows_node
            .and_then(|rows| lease.body::<RowsBody<S, R, P, A, RA, SE>>(rows))
            .and_then(|rows| rows.slot_node(slot))
            .and_then(|node| lease.body::<SlotRowBody<S, R, P, A, RA, SE>>(node))
            .is_some_and(|body| body.last_key == key && body.last_level != Level::Blank)
    }

    /// What a Build owes the table's state and node for its shape: a hold
    /// its head can no longer end goes, a split table that goes back to
    /// whole drops its sideways scroll (as does a fresh body that comes out
    /// whole, in Place), and a pinned table scrolls sideways (`SCROLLS_X`)
    /// only while `split`.
    fn settle_shape(
        &mut self,
        cx: &mut BuildCx<'_>,
        lens: Lens<S, TableState>,
        pinned: bool,
        split: bool,
    ) {
        if self.held_for != Some(lens) {
            // A fresh mount or a source swap: a resize drag that held this
            // state's shape may have ended with no Up or Cancel here (its
            // head unmounted with the table), and kui-core has no unmount
            // event to clear the hold sooner. A false kept marks nothing.
            self.held_for = Some(lens);
            cx.update(lens.state(), move |s, marks| {
                lens.get_mut(s).set_dragging(marks, false);
            });
            // The state's last panes left what they scrolled over, and how
            // far. Only a Measure tells whether this body is split, so the
            // Place after it settles that; a swap that leaves the layout as
            // it was runs no Place of its own.
            self.unplaced = true;
            self.split.settled.set(false);
            let node = cx.node();
            cx.dirty(node, LaneBits::from_bits(1 << PLACE));
        }
        if self.split.built.replace(split) && !split {
            // Back to whole: the panes go, and the sideways scroll goes
            // back to its start with nothing to scroll. A held table stays
            // split while it pins, so it goes whole under a drag only when
            // the app stops pinning: the scrolled head that may hold the
            // pointer goes with the panes, and hears no Up or Cancel, so
            // its hold goes too.
            cx.update(lens.state(), move |s, marks| {
                let st = lens.get_mut(s);
                st.set_dragging(marks, false);
                st.sideways_mut().reset(marks);
            });
        }
        if pinned {
            // Split, it scrolls its other columns sideways: a sideways
            // wheel sequence that begins at their edge stays with it.
            // Whole, it has nothing to scroll that way, and an outer
            // scroll keeps such a sequence. Set at each Build, since a
            // rebind gives the node its spec's flags, which leave it out.
            let node = cx.node();
            if let Some(mut flags) = cx.nodes().node(node).map(|n| n.flags()) {
                if split {
                    flags.insert(NodeFlags::SCROLLS_X);
                } else {
                    flags.remove(NodeFlags::SCROLLS_X);
                }
                let _ = cx.set_flags(node, flags);
            }
        }
    }

    /// A wheel on a pinned table: along the axis its sequence took
    /// ([`WheelLock`]), sideways through the table's sideways scroll, down
    /// through the rows' own move. Taken when it moved something; at an
    /// edge it goes on (a sequence begun there stays with the table, which
    /// scrolls both ways).
    fn pinned_wheel(
        &mut self,
        cx: &mut EventCx<'_>,
        table: Table<S, R, P, A, RA, SO, SE, RZ>,
        delta: Point,
        phase: WheelPhase,
    ) -> Handled {
        // A new sequence opens a lock: its `Began`, a fingers' wheel after
        // the last one lifted (a sequence whose `Began` went to a leaf that
        // unmounted, so the table never heard it), or momentum with no lift
        // before it. Momentum after a lift keeps the lock.
        let fingers = matches!(phase, WheelPhase::Began | WheelPhase::Changed);
        if phase == WheelPhase::Began
            || (fingers && self.wheel.lifted)
            || (phase == WheelPhase::MomentumBegan && !self.wheel.lifted)
        {
            self.wheel = WheelLock::OPEN;
        }
        let axis = if phase == WheelPhase::None {
            // A wheel click is a sequence of its own.
            dominant(delta)
        } else {
            if self.wheel.axis.is_none() {
                self.wheel.axis = dominant(delta);
            }
            self.wheel.axis
        };
        if phase == WheelPhase::Ended {
            self.wheel.lifted = true;
        }
        if phase.ends() {
            self.wheel = WheelLock::OPEN;
        }
        let moved = match axis {
            Some(Axis::Row) if delta.x.is_finite() && delta.x != 0.0 => {
                let at = TableXScroll(table.source.table);
                cx.update(at.state(), |s, marks| {
                    at.scroll_by(s, marks, ScrollAxes::Horizontal, [-delta.x, 0.0])[0]
                })
            }
            Some(Axis::Column) if delta.y.is_finite() && delta.y != 0.0 => {
                let at = TableScroll(table.source);
                cx.update(at.state(), |s, marks| {
                    at.scroll_by(s, marks, ScrollAxes::Vertical, [0.0, -delta.y])[1]
                })
            }
            _ => None,
        };
        if moved.unwrap_or(0.0) == 0.0 {
            Handled::No
        } else {
            Handled::Yes
        }
    }

    fn handle_key(
        &mut self,
        cx: &mut EventCx<'_>,
        table: Table<S, R, P, A, RA, SO, SE, RZ>,
        key: Key,
        pressed: bool,
        repeat: bool,
        modifiers: Modifiers,
    ) -> Handled {
        if !pressed {
            if let Some(bit) = table_key_bit(key)
                && (self.held_keys & bit) != 0
            {
                self.held_keys &= !bit;
                return Handled::Yes;
            }
            return Handled::No;
        }
        // A multi-select table also takes Shift with a key that moves the
        // cursor up or down, and the command key with A.
        let shift = modifiers == Modifiers::SHIFT;
        let all = modifiers == COMMAND && matches!(key, Key::Character('a' | 'A'));
        if !modifiers.is_empty() && !shift && !all {
            return Handled::No;
        }
        let lens = table.source.table;
        if all {
            return select_all(cx, table);
        }
        if shift && !is_multi(cx, &table) {
            return Handled::No;
        }
        let Some((bit, action)) = match_table_key(table.keys, table.enter, key) else {
            return Handled::No;
        };
        if shift && !matches!(action, TableKeyAction::Nav(verb) if verb.is_vertical()) {
            return Handled::No;
        }
        self.held_keys |= bit;
        match action {
            TableKeyAction::Nav(verb) => {
                let mut outcome = NavOutcome::Empty;
                let mut selected: Option<Cursor> = None;
                // Shift and a move select the rows from the anchor to the
                // cursor; a plain move the cursor's row alone.
                let gesture = if shift {
                    Gesture::Range { add: false }
                } else {
                    Gesture::Only
                };
                cx.update(lens.state(), |s, marks| {
                    let st = lens.get_mut(s);
                    let before = st.cursor_current();
                    outcome = st.nav_at(marks, verb);
                    if outcome == NavOutcome::Lost {
                        // The cursor's row is hidden: on from beside it.
                        outcome = st.nav_beside(marks, verb);
                    }
                    // The set holds band 0's keys: a move in a ladder's
                    // other band leaves it as it is. A plain up or down
                    // arrow at the edge keeps the cursor and makes its row
                    // the set; a side arrow there leaves it.
                    let at = match outcome {
                        NavOutcome::Moved(cursor) => Some(cursor),
                        NavOutcome::Edge if !shift && verb.is_vertical() => Some(before),
                        _ => None,
                    };
                    if let Some(
                        cursor @ Cursor {
                            key: Some(key),
                            band: 0,
                        },
                    ) = at
                        && st.pick(marks, key, gesture, before)
                    {
                        selected = Some(cursor);
                    }
                    table.source.settle(s, marks);
                });
                if let NavOutcome::Moved(cursor) = outcome {
                    table.on_pick.fire(
                        cx.lease(),
                        Picked {
                            cursor,
                            by: By::Key,
                        },
                    );
                }
                if let Some(cursor) = selected {
                    table.on_select.fire(
                        cx.lease(),
                        Selected {
                            cursor,
                            by: By::Key,
                        },
                    );
                }
            }
            TableKeyAction::Enter => {
                if !repeat {
                    let mut hit: Option<(u32, u8, u16)> = None;
                    cx.update(lens.state(), |s, _| {
                        hit = lens.get_mut(s).shown_cursor();
                    });
                    // A blank row fires nothing, as a pointer press on it
                    // does: read what its slot last painted.
                    if let Some((k, band, slot)) = hit
                        && self.painted_live(cx, slot, k)
                    {
                        let stamp = cx.stamp();
                        table.on_activate.fire(
                            cx.lease(),
                            RowHit {
                                key: k,
                                band,
                                col: 0,
                                stamp,
                            },
                        );
                    }
                }
            }
        }
        Handled::Yes
    }
}

impl<S, R, P, A, RA, SO, SE, RZ> Body for TableBody<S, R, P, A, RA, SO, SE, RZ>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
    SO: TableAction<SortSpec>,
    RZ: TableAction<Resized>,
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let table = rd.widget::<Table<S, R, P, A, RA, SO, SE, RZ>>();
        let st = rd.field(table.source.table);
        let slots = st.slots_len();
        let row_h = *rd.local(st.row_h_local());
        // Written once, at setup: this read never runs the Build again.
        let multi = *rd.local(st.multi_local());
        let head_h = table.effective_head_h(row_h);

        let full = all_cols_mask(table.cols.len());
        let tiered = if self.cols_len.get() != table.cols.len() {
            self.cols_len.set(table.cols.len());
            self.desired_mask.set(full);
            full
        } else {
            self.desired_mask.get() & full
        };
        // A pinned table hides no column: it scrolls them sideways.
        let pinned = table.pinned != 0;
        let col_mask = if pinned { full } else { tiered };
        self.built_mask.set(col_mask);
        if !pinned {
            self.split.desired.set(false);
        }
        let split = pinned && self.split.desired.get();
        let lens = table.source.table;
        self.settle_shape(cx, lens, pinned, split);
        let pane = if split { Pane::Pinned } else { Pane::Whole };

        let mut ui = Ui::new(cx.kids(), rd, table.look);
        let head = TableHeadNode {
            cols: table.cols,
            col_mask,
            actions: table.actions,
            table: table.source.table,
            figures: table.figures,
            text: table.text,
            head_h,
            scrollbar: table.scrollbar,
            on_sort: table.on_sort,
            on_resize: table.on_resize,
            resizable: table.resizable,
            pane,
            pinned,
        };
        ui.add(head);
        // Split: the head's other columns, in the sideways port.
        self.split.head_port = if split {
            ui.add(XPortNode {
                at: TableXScroll(lens),
                publishes: false,
                grip: table.resizable,
                child: TableHeadNode {
                    pane: Pane::Main,
                    ..head
                },
            })
        } else {
            None
        };
        let mut rows_node = None;
        // Its keys are the table's own: the cursor's, from a focused
        // control in a cell too.
        ui.scroll(TableScroll(table.source))
            .vertical()
            .scroll_keys(false)
            .scrollbar(table.scrollbar)
            .show(|ui| {
                rows_node = ui.add(RowsNode {
                    cols: table.cols,
                    col_mask,
                    actions: table.actions,
                    empty_text: table.empty_text,
                    source: table.source,
                    cell: table.cell,
                    ink: table.ink,
                    words: table.words,
                    texts: table.texts,
                    figures: table.figures,
                    text: table.text,
                    slots,
                    row_h,
                    multi,
                    alerts: table.alerts,
                    scrollbar: table.scrollbar,
                    on_pick: table.on_pick,
                    on_select: table.on_select,
                    on_activate: table.on_activate,
                    on_action: table.on_action,
                    split,
                });
            });
        self.rows_node = rows_node;
        // Pinned under the rows, outside their scroll. None without
        // `.totals()`: such a table's tree is as it was.
        self.split.totals_port = None;
        if let Some(totals) = table.totals {
            let row = TotalsNode {
                cols: table.cols,
                col_mask,
                actions: table.actions,
                table: table.source.table,
                totals,
                words: table.words,
                texts: table.texts,
                figures: table.figures,
                text: table.text,
                row_h,
                scrollbar: table.scrollbar,
                pane,
            };
            ui.add(row);
            // Split: its other columns, in the sideways port.
            if split {
                self.split.totals_port = ui.add(XPortNode {
                    at: TableXScroll(lens),
                    publishes: false,
                    grip: false,
                    child: TotalsNode {
                        pane: Pane::Main,
                        ..row
                    },
                });
            }
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let table = rd.widget::<Table<S, R, P, A, RA, SO, SE, RZ>>();
        let st = rd.field(table.source.table);
        let slots = st.slots_len();
        let row_h = *rd.local(st.row_h_local());
        let head_h = table.effective_head_h(row_h);
        // The totals row, a row tall, under the rows' scroll (none without
        // `.totals()`).
        let totals_h = if table.totals.is_some() { row_h } else { 0.0 };
        let c = cx.constraints();

        // The size this Measure returns when it asks for a Build: the box,
        // or the constant height under an unbounded one.
        let asked = || {
            let width = if c.max.width.is_finite() {
                c.max.width
            } else {
                c.min.width
            };
            let height = if c.max.height.is_finite() {
                c.max.height
            } else {
                (head_h + f32::from(slots) * row_h + totals_h).max(c.min.height)
            };
            c.constrain(Size::new(width, height))
        };
        let gutter = Gutter::new(table.scrollbar, || table.look.scroll_metrics(rd));
        let widths = rd.local(st.widths_local());
        // A split table's sideways port width, between the pinned column and
        // the action rail.
        let mut port_w = None;
        if table.pinned == 0 {
            // Column priority tiers (MT-D3 §3.4): check whether the set of
            // columns fitting `c.max.width` differs from what `Build` last
            // named.
            let desired = select_col_mask(
                cx,
                table.cols,
                widths,
                table.actions,
                table.figures,
                table.text,
                gutter,
                c.max.width,
            );
            if desired != self.built_mask.get() && cx.request_build() {
                self.desired_mask.set(desired);
                return asked();
            }
            self.split.settled.set(true);
        } else {
            // A pinned table splits while its columns overflow it. A resize
            // drag keeps a split table split until its up: the scrolled
            // head that may hold the pointer would go with the panes. A
            // whole one splits as a drag takes its columns past its width
            // (its head, which holds the pointer, stays, laying out the
            // pinned column), so no column is pushed under the action keys.
            let fit = pinned_fit(
                cx,
                table.cols,
                widths,
                table.actions,
                table.figures,
                table.text,
                gutter,
            );
            let built = self.split.built.get();
            let want = if built && *rd.local(st.dragging_local()) {
                true
            } else {
                c.max.width.is_finite()
                    && table.cols.len() > 1
                    && wants_split(built, fit.total, c.max.width)
            };
            if want != built && cx.request_build() {
                self.split.desired.set(want);
                return asked();
            }
            self.split.settled.set(want == built);
            self.split
                .pinned_w
                .set(fit.pinned.min(fit.room(c.max.width)));
            if built {
                port_w = Some(fit.port(c.max.width));
            }
        }

        let Some(head) = cx.first_child() else {
            return c.min;
        };

        let head_max_h = head_h.min(c.max.height);
        let head_c = if c.max.width.is_finite() {
            Constraints::tight(Size::new(c.max.width, head_max_h))
        } else {
            Constraints {
                min: Size::new(c.min.width, head_max_h),
                max: Size::new(f32::INFINITY, head_max_h),
            }
        };
        let head_size = cx.measure(head, head_c);
        // Split: the head's port beside its pinned column.
        let mut before_scroll = head;
        if let (Some(w), Some(port)) = (port_w, self.split.head_port) {
            let _ = cx.measure(port, Constraints::tight(Size::new(w, head_size.height)));
            before_scroll = port;
        }

        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            head_size.width.max(c.min.width)
        };
        let height = if c.max.height.is_finite() {
            c.max.height
        } else {
            (head_size.height + f32::from(slots) * row_h + totals_h).max(c.min.height)
        };
        let size = c.constrain(Size::new(width, height));

        if let Some(scroll) = cx.next_sibling(before_scroll) {
            // The totals row keeps its height while the head leaves room
            // for it; the rows' scroll takes the rest.
            let below = (size.height - head_size.height).max(0.0);
            let totals_h = totals_h.min(below);
            let scroll_h = below - totals_h;
            let _ = cx.measure(scroll, Constraints::tight(Size::new(size.width, scroll_h)));
            if table.totals.is_some()
                && let Some(totals) = cx.next_sibling(scroll)
            {
                let _ = cx.measure(totals, Constraints::tight(Size::new(size.width, totals_h)));
                if let (Some(w), Some(port)) = (port_w, self.split.totals_port) {
                    let _ = cx.measure(port, Constraints::tight(Size::new(w, totals_h)));
                }
            }
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        // The first Place of a fresh body's state with its shape settled:
        // whole, the table has nothing to scroll sideways, whatever the
        // state's last panes left (an outer scroll keeps a sideways wheel,
        // and the next split starts at the start). Split, it shows the
        // offset asked before. A table mounted hidden, or one whose split
        // waits for the next frame, is not settled yet.
        if self.unplaced && self.split.settled.get() {
            self.unplaced = false;
            if !self.split.built.get()
                && let Some(lens) = self.held_for
            {
                cx.update(lens.state(), move |s, marks| {
                    lens.get_mut(s).sideways_mut().reset(marks);
                });
            }
        }
        // A split table's ports sit past its pinned column, which a resize
        // moves: its Place reads the widths too.
        if self.split.built.get() {
            let table = rd.widget::<Table<S, R, P, A, RA, SO, SE, RZ>>();
            let _ = rd.local(rd.field(table.source.table).widths_local());
        }
        let x = self.split.pinned_w.get();
        if let Some(head) = cx.first_child() {
            cx.place(head, 0.0, 0.0);
            let head_h = cx.child_size(head).height;
            let mut before_scroll = head;
            if let Some(port) = self.split.head_port {
                cx.place(port, x, 0.0);
                before_scroll = port;
            }
            if let Some(scroll) = cx.next_sibling(before_scroll) {
                cx.place(scroll, 0.0, head_h);
                // The totals row, where one is mounted, under the rows.
                if let Some(totals) = cx.next_sibling(scroll) {
                    let y = head_h + cx.child_size(scroll).height;
                    cx.place(totals, 0.0, y);
                    if let Some(port) = self.split.totals_port {
                        cx.place(port, x, y);
                    }
                }
            }
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(table) = cx.widget::<Table<S, R, P, A, RA, SO, SE, RZ>>() else {
            return Handled::No;
        };
        let table = *table;
        match *event {
            Event::Wheel { delta, phase, .. } if table.pinned != 0 => {
                self.pinned_wheel(cx, *table, delta, phase)
            }
            Event::Wheel { delta, .. } => {
                if !delta.y.is_finite() || delta.y == 0.0 {
                    return Handled::No;
                }
                // A wheel that bubbles to the table itself (over the head):
                // the rows' own move, which realizes what it brings in.
                let at = TableScroll(table.source);
                let moved = cx
                    .update(at.state(), |s, marks| {
                        at.scroll_by(s, marks, ScrollAxes::Vertical, [0.0, -delta.y])[1]
                    })
                    .unwrap_or(0.0);
                if moved == 0.0 {
                    Handled::No
                } else {
                    Handled::Yes
                }
            }
            Event::Key {
                key,
                pressed,
                repeat,
                modifiers,
                ..
            } => self.handle_key(cx, *table, key, pressed, repeat, modifiers),
            // The Edit menu's Select All (its Command-A, where the app's
            // menu has one, comes as the command, not the key).
            Event::Command {
                command: Command::SelectAll,
                ..
            } => select_all(cx, *table),
            Event::Cancel | Event::FocusLost => {
                self.held_keys = 0;
                Handled::No
            }
            _ => Handled::No,
        }
    }
}

// ---------------------------------------------------------------------------
// Sticky header node (`Head`)
// ---------------------------------------------------------------------------

struct TableHeadNode<S, SO, RZ> {
    cols: &'static [Col],
    col_mask: u32,
    actions: &'static [RowAction],
    table: kui_core::phase::Lens<S, TableState>,
    figures: StyleId,
    text: StyleId,
    head_h: f32,
    scrollbar: bool,
    on_sort: SO,
    on_resize: RZ,
    resizable: bool,
    /// The columns it lays out: a split table has two heads.
    pane: Pane,
    /// Whether the table pins its first column ([`Table::pinned`]).
    pinned: bool,
}

impl<S, SO: Copy, RZ: Copy> Clone for TableHeadNode<S, SO, RZ> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, SO: Copy, RZ: Copy> Copy for TableHeadNode<S, SO, RZ> {}

impl<S, SO: PartialEq, RZ: PartialEq> PartialEq for TableHeadNode<S, SO, RZ> {
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.col_mask == other.col_mask
            && (std::ptr::eq(self.actions, other.actions) || self.actions == other.actions)
            && self.table == other.table
            && self.figures == other.figures
            && self.text == other.text
            && self.head_h.to_bits() == other.head_h.to_bits()
            && self.scrollbar == other.scrollbar
            && self.on_sort == other.on_sort
            && self.on_resize == other.on_resize
            && self.resizable == other.resizable
            && self.pane == other.pane
            && self.pinned == other.pinned
    }
}

/// Whether the column at `place` is one `pane` lays out.
const fn in_pane(pane: Pane, place: usize) -> bool {
    match pane {
        Pane::Whole => true,
        Pane::Pinned => place == 0,
        Pane::Main => place != 0,
    }
}

/// The sort mark's box, and the gap between it and its title.
const SORT_MARK: f32 = 12.0;
const MARK_GAP: f32 = 4.0;
/// The room a sortable head keeps beside each title for the mark.
const SORT_ROOM: f32 = SORT_MARK + MARK_GAP;

/// The width the title of `track` may take: its column's room, less the
/// sort mark's in a sortable head (`marks`), twice it for a centred title
/// so the mark fits beside it either way. Measure and Paint bound it alike,
/// so Paint draws the shape Measure made.
fn title_bound(track: &ColTrack, marks: bool) -> f32 {
    if !marks {
        return track.inner_w;
    }
    let room = if track.align == Align::Center {
        2.0 * SORT_ROOM
    } else {
        SORT_ROOM
    };
    (track.inner_w - room).max(0.0)
}

/// `v` in whole points, within `u16`'s range.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=u16::MAX first"
)]
fn whole_points(v: f32) -> u16 {
    v.clamp(0.0, f32::from(u16::MAX)) as u16
}

/// How far from a column's right edge, either side, a press resizes it:
/// a strip 6 points wide. A split table's pinned column ends where the
/// sideways port begins: the strip's right half is over the port
/// ([`XPortNode::grip`]).
pub(crate) const RESIZE_REACH: f32 = 3.0;

impl<S: State, SO: TableAction<SortSpec>, RZ: TableAction<Resized>> Widget
    for TableHeadNode<S, SO, RZ>
{
    type Body = TableHeadBody<S, SO, RZ>;

    fn spec(&self) -> MountSpec {
        // A title cut with an ellipsis draws up to 2 glyphs more than its
        // bytes (the three dots replace at least one character).
        let title_glyphs: u32 = self
            .cols
            .iter()
            .enumerate()
            .filter(|&(place, _)| in_pane(self.pane, place))
            .map(|(_, c)| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "column titles are short static strings"
                )]
                {
                    c.title.len() as u32 + 2
                }
            })
            .sum();
        // The fill and the scrolled shadow: a split table's scrolled head
        // draws neither.
        let quads = if self.pane == Pane::Main {
            0
        } else {
            1 + Part::TABLE_HEAD.cap()
        };
        let mut reserve = RecordReserve::NONE
            .records(KindId::Quad, quads)
            .glyph_run(title_glyphs);
        // The sort mark: one icon, one glyph.
        if SO::SET {
            reserve = reserve.glyph_run(1);
        }
        // A head that sorts or resizes takes the pointer; one that resizes
        // answers the cursor near a column's edge.
        let mut flags = NodeFlags::NONE;
        if SO::SET || self.resizable {
            flags |= NodeFlags::POINTER;
        }
        if self.resizable {
            flags |= NodeFlags::CURSOR;
        }
        MountSpec {
            flags,
            reserve,
            ..MountSpec::new(kinds::HEAD).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> TableHeadBody<S, SO, RZ> {
        TableHeadBody {
            tracks: RefCell::new(TrackCache::EMPTY),
            titles: StdCell::new([0.0; MAX_COLS]),
            press: HeadPress::None,
            _marker: PhantomData,
        }
    }
}

/// What a primary press on the head holds until its up.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HeadPress {
    None,
    /// A press on the title of the column at this place in the table's
    /// columns: a click there sorts by it.
    Sort(u8),
    /// A drag of the right edge of the column whose [`Col::id`] is `id`,
    /// begun at the window's `x` (not the head's: a scrolled head moves
    /// under the pointer as the drag changes what there is to scroll),
    /// which had the width `was` of its own (`0` for none): it moves the
    /// width from `start`, at most to `most` ([`TableHeadBody::drag_from`]).
    /// `wrote` is the width its last move wrote (`None` before one): the
    /// up reports that, so a write the app makes while the button is
    /// down is not taken for the drag's, and a cancel puts `was` back only
    /// while that write stands.
    /// The drag holds the column by its id, so it writes that column's
    /// width wherever the app's columns put it during the drag. `start`
    /// and `most` stay as the press measured them: a column set that
    /// changes during the drag may let it go past what the new columns fit
    /// (the tiers may then hide one), until the next drag.
    Resize {
        id: u8,
        x: f32,
        start: u16,
        most: u16,
        was: u16,
        wrote: Option<u16>,
    },
}

/// Sticky table header body.
///
/// Paints a flat header background fill (`Token::StickyBg` via the role map)
/// and active column titles, and draws [`Part::TABLE_HEAD`]'s shadow recipe only
/// while vertically scrolled (`!ListState::at_start()`). Never reads any
/// row or `count`, so data ticks and reorders skip it completely. A hidden
/// (zero-height) header draws nothing and reads no scroll state.
///
/// With [`Table::on_sort`] it marks the sorted column beside its title,
/// from the table's sort ([`TableState::sort`]), so a sort change repaints
/// the head alone; a click on a title fires the action. With
/// [`Table::resizable`] a drag on a column's right edge writes its width,
/// and its up fires [`Table::on_resize`] when the width changed.
pub struct TableHeadBody<S, SO = (), RZ = ()> {
    tracks: RefCell<TrackCache>,
    /// Each title's shaped width, by its column's place, as Measure shaped
    /// it: where Paint puts the sort mark.
    titles: StdCell<[f32; MAX_COLS]>,
    press: HeadPress,
    _marker: PhantomData<fn(&S, SO, RZ)>,
}

impl<S, SO, RZ> TableHeadBody<S, SO, RZ> {
    /// The box `[x0, x1]` of the column at `place` in the table's columns,
    /// as the last Measure laid it out; `None` for a column not shown (for
    /// tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn col_box(&self, place: u8) -> Option<[f32; 2]> {
        let tracks = self.tracks.borrow();
        tracks
            .as_slice()
            .iter()
            .find(|track| track.col_idx == place)
            .map(|track| [track.x0, track.x1])
    }

    /// Where the row's keys (or its right pad) begin, as the last Measure
    /// laid the head out: the columns' room (for tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn keys_x(&self) -> f32 {
        self.tracks.borrow().room
    }

    /// The track whose right edge is within [`RESIZE_REACH`] of `x`, the
    /// nearest, as its place in the table's columns, and how far.
    fn edge_at(&self, x: f32) -> Option<(u8, f32)> {
        let tracks = self.tracks.borrow();
        let mut best: Option<(u8, f32)> = None;
        for track in tracks.as_slice() {
            let off = (x - track.x1).abs();
            if off <= RESIZE_REACH && best.is_none_or(|(_, b)| off < b) {
                best = Some((track.col_idx, off));
            }
        }
        best
    }

    /// Where a resize drag of the column at `place`, whose width of its
    /// own is `was` (`0` for none), moves its width from, and the most it
    /// may write. It starts from `was` as laid out (at least
    /// [`MIN_COL_W`]), else from the column's width rounded up to a whole
    /// point, so a drag never narrows a column below its figures by a
    /// fraction. The most is the column's width with all the room the shown
    /// columns leave before the action keys: wider, the table would show
    /// fewer columns, maybe the dragged one, so a drag never changes which
    /// columns show. A table that pins its first column (`pinned`) scrolls
    /// the others: one of them widens as far as a width goes, and the
    /// pinned one as far as leaves a least column's room beside it.
    fn drag_from(&self, place: u8, was: u16, pinned: bool) -> Option<(u16, u16)> {
        let tracks = self.tracks.borrow();
        let shown = tracks.as_slice();
        let track = shown.iter().find(|track| track.col_idx == place)?;
        let laid = track.x1 - track.x0;
        let start = if was == 0 {
            laid.ceil()
        } else {
            f32::from(was).max(MIN_COL_W)
        };
        let free = shown
            .last()
            .map_or(0.0, |last| (tracks.room - last.x1).max(0.0));
        // A sliver under the room: the tiers add the same widths in
        // another order.
        let most = match (pinned, place) {
            (false, _) => (laid + free - 1.0 / 64.0).floor(),
            (true, 0) => (tracks.room - MIN_COL_W).floor(),
            (true, _) => f32::from(u16::MAX),
        };
        // A width under the least is laid out at the least: with no room
        // for the least, no width past the start fits (the Move caps at the
        // start).
        let most = if most < MIN_COL_W { 0.0 } else { most };
        Some((whole_points(start), whole_points(most)))
    }

    /// The place of the column whose title box holds `x`, if any (none in
    /// the action rail or the filler past the last column).
    fn title_at(&self, x: f32) -> Option<u8> {
        let tracks = self.tracks.borrow();
        tracks
            .as_slice()
            .iter()
            .find(|track| x >= track.x0 && x < track.x1)
            .map(|track| track.col_idx)
    }
}

impl<S: State, SO: TableAction<SortSpec>, RZ: TableAction<Resized>> TableHeadBody<S, SO, RZ> {
    /// The column whose right edge a press at `x` grips: its id, its width
    /// of its own (`0` for none) and where a drag of it moves from and to
    /// ([`Self::drag_from`]). It is the nearest edge within
    /// [`RESIZE_REACH`]. On the scrolled head of a split table, the pinned
    /// column's edge, where the sideways port begins, is one: a press
    /// within reach right of it grips it, as on a whole table, from the
    /// pinned head's layout (it wins a tie, as the earlier edge does on a
    /// head's own), never a scrolled column the pinned pane hides there.
    fn grip_at(
        &self,
        cx: &mut EventCx<'_>,
        head: &TableHeadNode<S, SO, RZ>,
        x: f32,
    ) -> Option<(u8, u16, (u16, u16))> {
        let own = self.edge_at(x);
        if head.pane == Pane::Main
            && let Some((port, seam)) = Self::seam_off(cx, x)
            && own.is_none_or(|(_, off)| seam <= off)
            && let Some(pinned) = Self::pinned_grip(cx, head, port)
        {
            return Some(pinned);
        }
        let (place, _) = own?;
        let id = head.cols.get(usize::from(place))?.id;
        let was = Self::width_of(cx, head, id);
        Some((id, was, self.drag_from(place, was, head.pinned)?))
    }

    /// [`Self::grip_at`] of the pinned column's edge, from the pinned
    /// head's layout: the first child of the table that holds the scrolled
    /// head's `port`.
    fn pinned_grip(
        cx: &mut EventCx<'_>,
        head: &TableHeadNode<S, SO, RZ>,
        port: NodeId,
    ) -> Option<(u8, u16, (u16, u16))> {
        let id = head.cols.first()?.id;
        let was = Self::width_of(cx, head, id);
        let lease = cx.lease();
        let table = lease.nodes().node(port)?.parent()?;
        let pinned = lease.nodes().children(table)?.first()?;
        let drag = lease.body::<Self>(pinned)?.drag_from(0, was, true)?;
        Some((id, was, drag))
    }

    /// The scrolled head's port, and how far right of its left edge (the
    /// pinned column's right edge) the head's `x` is, while within
    /// [`RESIZE_REACH`]: the head's `x` is in its content, which the port
    /// translates by the sideways offset.
    fn seam_off(cx: &mut EventCx<'_>, x: f32) -> Option<(NodeId, f32)> {
        let node = cx.node();
        let lease = cx.lease();
        let port = lease.nodes().node(node)?.parent()?;
        let off = x + lease.child_offset(port)[0];
        (off <= RESIZE_REACH).then_some((port, off))
    }

    /// Write `width` (points, `0` for the column's own) as the width of the
    /// column whose id is `id`.
    fn set_width(cx: &mut EventCx<'_>, head: &TableHeadNode<S, SO, RZ>, id: u8, width: u16) {
        let lens = head.table;
        cx.update(lens.state(), |s, marks| {
            lens.get_mut(s)
                .set_column_width(marks, id, (width != 0).then_some(width));
        });
    }

    /// A resize drag on a pinned table's head began (`on`) or ended: a
    /// split table stays split while one holds the head. An end clears the
    /// hold whatever the table pins now (it may have stopped pinning since
    /// the drag began); a write of the same value marks nothing.
    fn set_dragging(cx: &mut EventCx<'_>, head: &TableHeadNode<S, SO, RZ>, on: bool) {
        if on && !head.pinned {
            return;
        }
        let lens = head.table;
        cx.update(lens.state(), |s, marks| {
            lens.get_mut(s).set_dragging(marks, on);
        });
    }

    /// The width of its own the column whose id is `id` has now (`0` for
    /// none).
    fn width_of(cx: &mut EventCx<'_>, head: &TableHeadNode<S, SO, RZ>, id: u8) -> u16 {
        let lease = cx.lease();
        lease
            .state(head.table.state())
            .and_then(|s| head.table.get(s).column_width(lease, id))
            .unwrap_or(0)
    }

    /// A resize drag of the column whose id is `id`, which had the width
    /// `was` of its own when it began and to which its last move wrote
    /// `wrote` (`None`: it never moved), ended with the pointer's up: fire
    /// [`Table::on_resize`] with the width the drag wrote, when that
    /// differs from `was`. A move that changes the width writes one above
    /// `0` (a move that does not writes `was`), so the word always
    /// carries `Some`. Reads nothing.
    fn resized(
        cx: &mut EventCx<'_>,
        head: &TableHeadNode<S, SO, RZ>,
        id: u8,
        was: u16,
        wrote: Option<u16>,
    ) {
        if let Some(width) = wrote
            && width != was
        {
            let width = Some(width);
            head.on_resize.fire(cx.lease(), Resized { col: id, width });
        }
    }

    /// A click on the title of the column at `place`: by it, the least
    /// first, or, when the head marks it, the other way.
    fn sort_by(cx: &mut EventCx<'_>, head: &TableHeadNode<S, SO, RZ>, place: u8) {
        let Some(col) = head.cols.get(usize::from(place)) else {
            return;
        };
        let lease = cx.lease();
        let now = lease
            .state(head.table.state())
            .map_or(SortSpec::KEYS, |s| head.table.get(s).sort(lease));
        let dir = if now.col == Some(col.id) && now.dir == Dir::Asc {
            Dir::Desc
        } else {
            Dir::Asc
        };
        let sort = match dir {
            Dir::Asc => SortSpec::asc(col.id),
            Dir::Desc => SortSpec::desc(col.id),
        };
        head.on_sort.fire(lease, sort);
    }
}

impl<S: State, SO: TableAction<SortSpec>, RZ: TableAction<Resized>> Body
    for TableHeadBody<S, SO, RZ>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let head = rd.widget::<TableHeadNode<S, SO, RZ>>();
        let c = cx.constraints();
        let widths = rd.local(rd.field(head.table).widths_local());
        // The header draws its titles in its own height, not a row's (F-644).
        let tracks = compute_tracks_masked(
            cx,
            head.cols,
            head.col_mask,
            widths,
            head.actions,
            head.figures,
            head.text,
            LineFit::head(head.head_h),
            Gutter::new(head.scrollbar, || head.look.scroll_metrics(rd)),
            c.max.width,
            head.pane,
        );
        // A hidden (zero-height) header paints nothing, so shapes no title.
        // A sortable head keeps the mark's room beside every title, so a
        // sort change shapes and lays out nothing.
        let mut titles = [0.0_f32; MAX_COLS];
        if head.head_h != 0.0 {
            for track in tracks.as_slice() {
                let title = head.cols[usize::from(track.col_idx)].title;
                if !title.is_empty() {
                    let bound = title_bound(track, SO::SET);
                    titles[usize::from(track.col_idx)] =
                        cx.text_within(title, head.text, bound).size.width;
                }
            }
        }
        self.titles.set(titles);
        *self.tracks.borrow_mut() = tracks;
        c.constrain(Size::new(tracks.total_width, head.head_h))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let head = rd.widget::<TableHeadNode<S, SO, RZ>>();
        let look = head.look;
        // The titles sit where Measure laid the columns out: a width a
        // resize wrote paints them again, though the head's size stays.
        let _ = rd.local(rd.field(head.table).widths_local());

        // A split table's scrolled head draws its titles over the pinned
        // head's fill and shadow, which span the table.
        let backed = head.pane != Pane::Main;
        if backed {
            // Flat head background token (no recipe read at offset 0).
            cx.fill_rect(
                [0.0, 0.0, size.width, size.height],
                look.paint(role_token(Role::HeadBg)),
            );
        }

        // TABLE_HEAD part's scrolled shadow strip, read & drawn only while
        // vertically scrolled (`at_start[1] == false`).
        if backed && !*rd.local(rd.field(head.table).list_ref().at_start()) {
            let recipe = look.recipe(rd, Part::TABLE_HEAD, Finish::Neutral);
            let _ = paint_part(
                cx,
                look,
                PartDraw::new(
                    recipe,
                    WidgetState::Idle,
                    [0.0, 0.0, size.width, size.height],
                ),
            );
        }

        let ink = look.paint(role_token(Role::HeadInk));
        let anchor_y = 0.5 * size.height;
        let tracks = self.tracks.get_mut();
        let titles = self.titles.get_mut();
        // Each title where its column's alignment puts it, bounded as
        // Measure shaped it.
        for track in tracks.as_slice() {
            let title = head.cols[usize::from(track.col_idx)].title;
            if !title.is_empty() {
                cx.text_str_within(
                    [track.anchor_x, anchor_y],
                    title,
                    head.text,
                    title_bound(track, SO::SET),
                    Align2::new(track.align, Align::Center),
                    ink,
                );
            }
        }
        if !SO::SET {
            return;
        }
        // The sort mark, read here only: a sort change repaints the head.
        let sort = *rd.local(rd.field(head.table).sort_local());
        let Some(col) = sort.col else {
            return;
        };
        let Some(track) = tracks
            .as_slice()
            .iter()
            .find(|track| head.cols[usize::from(track.col_idx)].id == col)
        else {
            return;
        };
        let Some(roles) = look.glyphs(rd) else {
            return;
        };
        let glyph = match sort.dir {
            Dir::Asc => Glyph::SortUp,
            Dir::Desc => Glyph::SortDown,
        };
        // Before a right-aligned title, after the others.
        let title_w = titles[usize::from(track.col_idx)];
        let x0 = match track.align {
            Align::Max => track.anchor_x - title_w - MARK_GAP - SORT_MARK,
            Align::Center => track.anchor_x + 0.5 * title_w + MARK_GAP,
            Align::Min => track.anchor_x + title_w + MARK_GAP,
        };
        // A last column cut narrower than the mark (the action keys take
        // the rest) draws none, rather than over its neighbour.
        if x0 < track.x0 || x0 + SORT_MARK > track.x1 {
            return;
        }
        let half = 0.5 * SORT_MARK;
        let _drawn = paint_icon(
            cx,
            [x0, anchor_y - half, x0 + SORT_MARK, anchor_y + half],
            roles.icon(glyph),
            roles.weights(),
            IconSize::S12,
            ink,
        );
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let head = cx.widget::<TableHeadNode<S, SO, RZ>>()?;
        let near =
            matches!(self.press, HeadPress::Resize { .. }) || self.edge_at(cx.local().x).is_some();
        (head.resizable && near).then_some(CursorIcon::ColResize)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(head) = cx.widget::<TableHeadNode<S, SO, RZ>>() else {
            return Handled::No;
        };
        let head = *head;
        match *event {
            Event::Down {
                button: PointerButton::Primary,
                at,
                ..
            } => {
                if head.resizable
                    && let Some((id, was, (start, most))) = self.grip_at(cx, &head, at.x)
                {
                    self.press = HeadPress::Resize {
                        id,
                        x: at.x + cx.origin().x,
                        start,
                        most,
                        was,
                        wrote: None,
                    };
                    Self::set_dragging(cx, &head, true);
                    cx.capture();
                    return Handled::Yes;
                }
                match self.title_at(at.x) {
                    Some(place) if SO::SET => {
                        self.press = HeadPress::Sort(place);
                        Handled::Yes
                    }
                    _ => {
                        self.press = HeadPress::None;
                        Handled::No
                    }
                }
            }
            // The width follows the pointer in whole points, from where the
            // drag starts, at least `MIN_COL_W` and at most what still fits.
            // A move that leaves it where it started (none, or none the
            // least or the room allows) gives the column back its own width.
            Event::Move { at } => match self.press {
                HeadPress::Resize {
                    id,
                    x,
                    start,
                    most,
                    was,
                    ref mut wrote,
                } => {
                    let d = (at.x + cx.origin().x - x).round();
                    // The least first, then the room: a column laid out under
                    // the least on a full row does not grow past the room.
                    let cap = f32::from(most.max(start));
                    let to = whole_points((f32::from(start) + d).max(MIN_COL_W).min(cap));
                    let moved = (d > 0.0 && to > start) || (d < 0.0 && to < start);
                    let width = if moved { to } else { was };
                    *wrote = Some(width);
                    Self::set_width(cx, &head, id, width);
                    Handled::Yes
                }
                _ => Handled::No,
            },
            Event::Up {
                button: PointerButton::Primary,
                ..
            } => match self.press {
                HeadPress::Resize { id, was, wrote, .. } => {
                    self.press = HeadPress::None;
                    Self::set_dragging(cx, &head, false);
                    Self::resized(cx, &head, id, was, wrote);
                    Handled::Yes
                }
                HeadPress::Sort(_) => Handled::Yes,
                HeadPress::None => Handled::No,
            },
            Event::Click {
                button: PointerButton::Primary,
                at,
                ..
            } => {
                let press = std::mem::replace(&mut self.press, HeadPress::None);
                match press {
                    HeadPress::Sort(place) if self.title_at(at.x) == Some(place) => {
                        Self::sort_by(cx, &head, place);
                        Handled::Yes
                    }
                    _ => Handled::No,
                }
            }
            // A resize is the head's own: an ancestor that took the pointer
            // on its drag or long press would cancel it.
            Event::DragStart { .. } | Event::LongPress { .. }
                if matches!(self.press, HeadPress::Resize { .. }) =>
            {
                Handled::Yes
            }
            // A drag the system took back puts the column's width back
            // while the drag's own write stands, and fires nothing: a write
            // the app made while the button was down (on a press with no
            // move, or after the last move) is the app's, and stays.
            Event::Cancel => {
                if let HeadPress::Resize { id, was, wrote, .. } = self.press {
                    if wrote.is_some_and(|width| width == Self::width_of(cx, &head, id)) {
                        Self::set_width(cx, &head, id, was);
                    }
                    Self::set_dragging(cx, &head, false);
                }
                self.press = HeadPress::None;
                Handled::No
            }
            _ => Handled::No,
        }
    }
}

// ---------------------------------------------------------------------------
// Rows container (`Rows`)
// ---------------------------------------------------------------------------

struct RowsNode<S, R, P, A, RA, SE> {
    cols: &'static [Col],
    col_mask: u32,
    actions: &'static [RowAction],
    empty_text: &'static str,
    source: Source<S, R>,
    cell: CellFn<R>,
    ink: InkFn<S, R>,
    words: &'static [&'static str],
    texts: TextsFn<S>,
    figures: StyleId,
    text: StyleId,
    slots: u16,
    row_h: f32,
    /// Whether the table selects many rows (`TableState::multi_select`):
    /// Rows' and the selection node's Paint read the set only then.
    multi: bool,
    alerts: bool,
    scrollbar: bool,
    on_pick: P,
    on_select: SE,
    on_activate: A,
    on_action: RA,
    /// Split into panes: the slots draw the pinned column, and the other
    /// columns draw in the sideways port.
    split: bool,
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SE: Copy> Clone for RowsNode<S, R, P, A, RA, SE> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SE: Copy> Copy for RowsNode<S, R, P, A, RA, SE> {}

impl<S, R, P: PartialEq, A: PartialEq, RA: PartialEq, SE: PartialEq> PartialEq
    for RowsNode<S, R, P, A, RA, SE>
{
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.col_mask == other.col_mask
            && (std::ptr::eq(self.actions, other.actions) || self.actions == other.actions)
            && self.empty_text == other.empty_text
            && self.source == other.source
            && std::ptr::fn_addr_eq(self.cell, other.cell)
            && std::ptr::fn_addr_eq(self.ink, other.ink)
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && std::ptr::fn_addr_eq(self.texts, other.texts)
            && self.figures == other.figures
            && self.text == other.text
            && self.slots == other.slots
            && self.scrollbar == other.scrollbar
            && self.row_h.to_bits() == other.row_h.to_bits()
            && self.multi == other.multi
            && self.alerts == other.alerts
            && self.on_pick == other.on_pick
            && self.on_select == other.on_select
            && self.on_activate == other.on_activate
            && self.on_action == other.on_action
            && self.split == other.split
    }
}

impl<S, R, P, A, RA, SE> Widget for RowsNode<S, R, P, A, RA, SE>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    type Body = RowsBody<S, R, P, A, RA, SE>;

    fn spec(&self) -> MountSpec {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "empty_text is a short static prompt"
        )]
        let text_reserve = 64_u32.max(self.empty_text.len() as u32);
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE
                .records(KindId::Quad, u32::from(self.slots))
                .glyph_run(text_reserve),
            ..MountSpec::new(kinds::ROWS).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> RowsBody<S, R, P, A, RA, SE> {
        RowsBody {
            placed_for: None,
            slot_nodes: Vec::new(),
            port: None,
            pinned_w: StdCell::new(0.0),
            _marker: PhantomData,
        }
    }
}

/// Container holding the table-owned selection and hover nodes and the
/// mounted [`SlotRowBody`] pool, painting flat row background fills and the
/// empty line.
///
/// `RowsBody` reads the table's row count and which slots show a row in
/// `Measure`, and the layout (each slot's position) in `Place` and `Paint`,
/// and puts each slot at its position from the rows' base: a shift or a
/// step moves rows between live slots and measures nothing. A slot that
/// shows no row is left unmeasured, so it paints nothing and takes no
/// pointer hits.
pub struct RowsBody<S, R, P = (), A = (), RA = (), SE = ()> {
    /// The table this mount last placed. The first Place, and the first
    /// after a source swap, drop the pointer slot and the hover the new
    /// table kept from when this mount did not show it; after a swap the
    /// old table's are dropped too (a swapped-away table gets no `Leave`;
    /// an unmounted one does).
    placed_for: Option<kui_core::phase::Lens<S, TableState>>,
    /// Each slot's node, by slot index, as the last Build mounted them.
    slot_nodes: Vec<Option<NodeId>>,
    /// A split table's sideways port, after the slots, as the last Build
    /// mounted it.
    port: Option<NodeId>,
    /// The pinned column's box width, as the last Measure laid it out:
    /// where Place puts the port.
    pinned_w: StdCell<f32>,
    _marker: TableMarker<S, R, P, A, RA, SE>,
}

impl<S, R, P, A, RA, SE> RowsBody<S, R, P, A, RA, SE> {
    fn slot_node(&self, slot: u16) -> Option<NodeId> {
        self.slot_nodes.get(usize::from(slot)).copied().flatten()
    }
}

impl<S, R, P, A, RA, SE> Body for RowsBody<S, R, P, A, RA, SE>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let rows = rd.widget::<RowsNode<S, R, P, A, RA, SE>>();
        let mut ui = Ui::new(cx.kids(), rd, rows.look);

        // Table-owned Selection and Hover nodes mount FIRST so they paint above
        // Rows' flat fills and strictly beneath all SlotRows (MT-D3 §3.3).
        ui.add(
            SelectionNode {
                table: rows.source.table,
                row_h: rows.row_h,
                multi: rows.multi,
            }
            .key(u64::MAX - 2),
        );
        ui.add(
            HoverNode {
                cols: rows.cols,
                col_mask: rows.col_mask,
                actions: rows.actions,
                source: rows.source,
                ink: rows.ink,
                figures: rows.figures,
                text: rows.text,
                row_h: rows.row_h,
                scrollbar: rows.scrollbar,
            }
            .key(u64::MAX - 1),
        );

        // The slot node list keeps its capacity across Builds (a tier
        // crossing rebuilds): it grows only at the first.
        self.slot_nodes.clear();
        self.slot_nodes.reserve(usize::from(rows.slots));
        let row = SlotRow {
            slot: 0,
            cols: rows.cols,
            col_mask: rows.col_mask,
            actions: rows.actions,
            source: rows.source,
            cell: rows.cell,
            ink: rows.ink,
            words: rows.words,
            texts: rows.texts,
            figures: rows.figures,
            text: rows.text,
            row_h: rows.row_h,
            alerts: rows.alerts,
            scrollbar: rows.scrollbar,
            on_pick: rows.on_pick,
            on_select: rows.on_select,
            on_activate: rows.on_activate,
            on_action: rows.on_action,
            pane: if rows.split {
                Pane::Pinned
            } else {
                Pane::Whole
            },
        };
        for slot in 0..rows.slots {
            let node = ui.add(
                SlotRow { slot, ..row }
                    // The alerts flag decides the mount-fixed WAKES bit, so
                    // it is part of the key: flipping it remounts the slot.
                    .key(u64::from(slot) | (u64::from(rows.alerts) << 16)),
            );
            self.slot_nodes.push(node);
        }
        // Split: the other columns' slots, in the sideways port, over the
        // pinned slots (they take the presses between the pinned column
        // and the keys).
        self.port = if rows.split {
            ui.add(XPortNode {
                at: TableXScroll(rows.source.table),
                publishes: true,
                grip: false,
                child: MainPaneNode {
                    slots: rows.slots,
                    row: SlotRow {
                        actions: &[],
                        alerts: false,
                        pane: Pane::Main,
                        ..row
                    },
                },
            })
        } else {
            None
        };
        drop(ui);
        // Past the pool the rows realized follow the viewport. One this
        // body is measured under that needs rows the writers did not
        // realize (it grew), or a reveal that waited for it, is realized at
        // this Build's boundary, in F-132's round, before Measure and Place
        // run (at the port's Place boundary it would move slots after Place).
        // A fed table's slots that a writer outside the table re-keyed
        // (`owed`) are settled here too, before any slot paints.
        let st = rd.field(rows.source.table);
        let fed = rows.source.fed_source().is_some();
        if fed {
            let _ = rd.local(st.owed_local());
        }
        // The constraints are read past the pool only: a table its pool
        // covers builds on no resize.
        let vh = if *rd.local(st.past_pool_local()) {
            cx.constraints().map(|c| c.min.height)
        } else {
            None
        };
        if vh.is_some() || fed {
            let source = rows.source;
            cx.update(source.table.state(), move |s, marks| {
                if let Some(vh) = vh {
                    source.table.get_mut(s).realize_for(marks, vh);
                }
                source.bind_mirror(s);
                source.settle(s, marks);
            });
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let rows = rd.widget::<RowsNode<S, R, P, A, RA, SE>>();
        let st = rd.field(rows.source.table);
        let count = *rd.local(st.list_ref().count_local());
        let base = *rd.local(st.list_ref().base_local());
        let live = rd.local(st.live_local());
        let c = cx.constraints();
        let widths = rd.local(st.widths_local());
        let tracks = compute_tracks_masked(
            cx,
            rows.cols,
            rows.col_mask,
            widths,
            rows.actions,
            rows.figures,
            rows.text,
            LineFit::row(rows.row_h),
            Gutter::new(rows.scrollbar, || rows.look.scroll_metrics(rd)),
            c.max.width,
            if rows.split {
                Pane::Pinned
            } else {
                Pane::Whole
            },
        );
        preshape_words(cx, &tracks, rows.words, rows.text);

        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            tracks.total_width
        };
        // Every slot is one snapped pitch tall, so the rows tile the device
        // grid as the model's extent counts them.
        let scale = cx.scale();
        let pitch = snap_pitch(rows.row_h, scale);
        let extra_row = u32::from(count == 0 && !rows.empty_text.is_empty());
        let body = count.saturating_sub(base).min(BODY_ROWS) + extra_row;
        let height = pos_y(body, 0, pitch);
        let size = c.constrain(Size::new(width, height));

        if count == 0 && !rows.empty_text.is_empty() {
            let _ = cx.text_within(
                rows.empty_text,
                rows.text,
                (size.width - 2.0 * CELL_PAD_X).max(0.0),
            );
        }

        // First two children are SelectionNode and HoverNode, measured to
        // every slot's box whatever the count, so a count change measures,
        // places and paints neither.
        // Their box is rounded up to 1,024 rows, so a count change inside a
        // block measures, places and paints neither.
        let span = count
            .saturating_sub(base)
            .max(u32::from(rows.slots))
            .max(1)
            .next_multiple_of(1_024)
            .min(BODY_ROWS);
        let nodes_c = Constraints::tight(Size::new(size.width, pos_y(span, 0, pitch)));
        let Some(selection) = cx.first_child() else {
            return size;
        };
        let _ = cx.measure(selection, nodes_c);
        let Some(hover) = cx.next_sibling(selection) else {
            return size;
        };
        let _ = cx.measure(hover, nodes_c);

        // Remaining children are the slot pool: a slot that shows no row
        // stays unmeasured, paints nothing, and takes 0 hits.
        let slot_c = Constraints::tight(Size::new(size.width, pitch));
        let mut child = cx.next_sibling(hover);
        let mut idx = 0_usize;
        while let Some(node) = child {
            if live.get(idx).copied().unwrap_or(false) {
                let _ = cx.measure(node, slot_c);
            }
            idx += 1;
            child = cx.next_sibling(node);
        }
        // Split: the sideways port, past the pinned column and before the
        // keys, as tall as the most rows the body places, so a count
        // change never measures it again.
        if let Some(port) = self.port {
            let pinned_w = tracks.as_slice().first().map_or(0.0, |t| t.x1);
            self.pinned_w.set(pinned_w);
            let port_c = Size::new(
                port_width(tracks.room, pinned_w),
                pos_y(BODY_ROWS, 0, pitch),
            );
            let _ = cx.measure(port, Constraints::tight(port_c));
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let rows = rd.widget::<RowsNode<S, R, P, A, RA, SE>>();
        let lens = rows.source.table;
        if self.placed_for != Some(lens) {
            // A source swap: the old source's pointer slot and hover were
            // over this node, which shows it no more and heard no `Leave`
            // (its props changed; it stayed). A `set_rows` made while that
            // source is not shown must not anchor on them. A table that
            // unmounted hovered hears its `Leave`, but at the next
            // check, so a write made before it still anchored; a fresh
            // mount drops the new source's pointer and hover for that.
            // Either way they are from before this node showed it. A table
            // state shows in one mount at a time: its pointer is one slot.
            if let Some(old) = self.placed_for.replace(lens) {
                cx.update(old.state(), move |s, marks| {
                    old.get_mut(s).forget_pointer(marks);
                });
            }
            cx.update(lens.state(), move |s, marks| {
                lens.get_mut(s).forget_pointer(marks);
            });
        }
        let st = rd.field(rows.source.table);
        let base = *rd.local(st.list_ref().base_local());
        let layout = rd.local(st.layout_local());
        let Some(selection) = cx.first_child() else {
            return;
        };
        cx.place(selection, 0.0, 0.0);
        let Some(hover) = cx.next_sibling(selection) else {
            return;
        };
        cx.place(hover, 0.0, 0.0);

        let pitch = snap_pitch(rows.row_h, cx.scale());
        let mut child = cx.next_sibling(hover);
        let mut idx = 0_usize;
        while let Some(node) = child {
            if let Some(&pos) = layout.get(idx)
                && pos != FREE
            {
                cx.place(node, 0.0, pos_y(pos, base, pitch));
            }
            idx += 1;
            child = cx.next_sibling(node);
        }
        // Split: the port past the pinned column, which a resize moves.
        if let Some(port) = self.port {
            let _ = rd.local(st.widths_local());
            cx.place(port, self.pinned_w.get(), 0.0);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let rows = rd.widget::<RowsNode<S, R, P, A, RA, SE>>();
        let look = rows.look;
        let st = rd.field(rows.source.table);
        let count = *rd.local(st.list_ref().count_local());
        let base = *rd.local(st.list_ref().base_local());
        let layout = rd.local(st.layout_local());
        let width = size.width;
        let base_fill = look.paint(role_token(Role::RowBase));
        let alt_fill = look.paint(role_token(Role::RowAlt));

        // Fills alternate by position, not slot. A multi-select table's
        // selected rows take the selected fill: Rows reads the set and the
        // keys of the slots in view only while some row is selected, so a
        // selection change repaints Rows (and the selection node), never a
        // slot. A single-select table's Rows reads no set.
        let picks = if rows.multi {
            Some(rd.local(st.picks_local())).filter(|picks| picks.count() != 0)
        } else {
            None
        };
        let pitch = snap_pitch(rows.row_h, cx.scale());
        if let Some(picks) = picks {
            // Its fill is read only while some row is selected.
            let picked_fill = look.paint(role_token(Role::RowSelected));
            for (slot, &pos) in layout.iter().enumerate().filter(|&(_, &p)| p != FREE) {
                let y0 = pos_y(pos, base, pitch);
                let fill = if picks.contains(rd.local(&st.slots_slice()[slot]).keys[0]) {
                    picked_fill
                } else if pos % 2 == 0 {
                    base_fill
                } else {
                    alt_fill
                };
                cx.fill_rect([0.0, y0, width, y0 + pitch], fill);
            }
        } else {
            for &pos in layout.iter().filter(|&&p| p != FREE) {
                let y0 = pos_y(pos, base, pitch);
                let fill = if pos % 2 == 0 { base_fill } else { alt_fill };
                cx.fill_rect([0.0, y0, width, y0 + pitch], fill);
            }
        }

        let muted = look.paint(role_token(Role::MutedInk));
        let max_w = (width - 2.0 * CELL_PAD_X).max(0.0);
        if count == 0 && !rows.empty_text.is_empty() {
            cx.text_str_within(
                [CELL_PAD_X, 0.5 * rows.row_h],
                rows.empty_text,
                rows.text,
                max_w,
                Align2::new(Align::Min, Align::Center),
                muted,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// A split table's scrolled rows (`MainPane`)
// ---------------------------------------------------------------------------

/// The other columns of a split table's rows ([`Table::pinned`]): a slot
/// node a pool slot, under the rows' sideways port, each drawing its row's
/// columns past the first, from x 0, with no keys. They take the presses
/// over those columns (in their own coordinates, as a whole row's would).
struct MainPaneNode<S, R, P, A, RA, SE> {
    slots: u16,
    /// What each slot draws, but its index.
    row: SlotRow<S, R, P, A, RA, SE>,
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SE: Copy> Clone for MainPaneNode<S, R, P, A, RA, SE> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SE: Copy> Copy for MainPaneNode<S, R, P, A, RA, SE> {}

impl<S, R, P: PartialEq, A: PartialEq, RA: PartialEq, SE: PartialEq> PartialEq
    for MainPaneNode<S, R, P, A, RA, SE>
{
    fn eq(&self, other: &Self) -> bool {
        self.slots == other.slots && self.row == other.row
    }
}

impl<S, R, P, A, RA, SE> Widget for MainPaneNode<S, R, P, A, RA, SE>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    type Body = MainPaneBody<S, R, P, A, RA, SE>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE,
            ..MountSpec::new(kinds::MAIN_PANE).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> MainPaneBody<S, R, P, A, RA, SE> {
        MainPaneBody(PhantomData)
    }
}

/// The body of [`MainPaneNode`]: it measures and places its slots as
/// `Rows` does the pinned ones, from the same cells (which slots show a
/// row in Measure, where in Place).
struct MainPaneBody<S, R, P, A, RA, SE>(TableMarker<S, R, P, A, RA, SE>);

impl<S, R, P, A, RA, SE> Body for MainPaneBody<S, R, P, A, RA, SE>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let pane = rd.widget::<MainPaneNode<S, R, P, A, RA, SE>>();
        let row = pane.row;
        let mut ui = Ui::new(cx.kids(), rd, pane.look);
        for slot in 0..pane.slots {
            ui.add(SlotRow { slot, ..row }.key(u64::from(slot)));
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let pane = rd.widget::<MainPaneNode<S, R, P, A, RA, SE>>();
        let row = pane.row;
        let st = rd.field(row.source.table);
        let live = rd.local(st.live_local());
        let c = cx.constraints();
        let widths = rd.local(st.widths_local());
        let tracks = compute_tracks_masked(
            cx,
            row.cols,
            row.col_mask,
            widths,
            &[],
            row.figures,
            row.text,
            LineFit::row(row.row_h),
            Gutter::new(row.scrollbar, || pane.look.scroll_metrics(rd)),
            f32::INFINITY,
            Pane::Main,
        );
        preshape_words(cx, &tracks, row.words, row.text);
        let size = c.constrain(Size::new(tracks.total_width, c.max.height));
        let pitch = snap_pitch(row.row_h, cx.scale());
        let slot_c = Constraints::tight(Size::new(size.width, pitch));
        let mut child = cx.first_child();
        let mut idx = 0_usize;
        while let Some(node) = child {
            if live.get(idx).copied().unwrap_or(false) {
                let _ = cx.measure(node, slot_c);
            }
            idx += 1;
            child = cx.next_sibling(node);
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let pane = rd.widget::<MainPaneNode<S, R, P, A, RA, SE>>();
        let st = rd.field(pane.row.source.table);
        let base = *rd.local(st.list_ref().base_local());
        let layout = rd.local(st.layout_local());
        let pitch = snap_pitch(pane.row.row_h, cx.scale());
        let mut child = cx.first_child();
        let mut idx = 0_usize;
        while let Some(node) = child {
            if let Some(&pos) = layout.get(idx)
                && pos != FREE
            {
                cx.place(node, 0.0, pos_y(pos, base, pitch));
            }
            idx += 1;
            child = cx.next_sibling(node);
        }
    }
}

/// Slot `slot`'s box `[y0, y1]` within `Rows`, as Rows places it: `None`
/// while it shows no row.
fn slot_box(
    rd: &Rd<'_, lane::Paint>,
    table: &TableState,
    slot: u16,
    row_h: f32,
    scale: f32,
) -> Option<[f32; 2]> {
    let pos = *rd.local(table.layout_local()).get(usize::from(slot))?;
    if pos == FREE {
        return None;
    }
    let base = *rd.local(table.list_ref().base_local());
    let pitch = snap_pitch(row_h, scale);
    let y0 = pos_y(pos, base, pitch);
    Some([y0, y0 + pitch])
}

// ---------------------------------------------------------------------------
// Table-owned selection node (`Selection`)
// ---------------------------------------------------------------------------

struct SelectionNode<S> {
    table: kui_core::phase::Lens<S, TableState>,
    row_h: f32,
    /// Whether the table selects many rows: its Paint reads the set only
    /// then.
    multi: bool,
}

impl<S> Clone for SelectionNode<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for SelectionNode<S> {}

impl<S> PartialEq for SelectionNode<S> {
    fn eq(&self, other: &Self) -> bool {
        self.table == other.table
            && self.row_h.to_bits() == other.row_h.to_bits()
            && self.multi == other.multi
    }
}

impl<S: State> Widget for SelectionNode<S> {
    type Body = SelectionBody<S>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE.records(KindId::Quad, Part::ROW.cap()),
            ..MountSpec::new(kinds::SELECTION).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> SelectionBody<S> {
        SelectionBody {
            pitch: [f32::NAN; 3],
            _state: PhantomData,
        }
    }
}

/// Table-owned selection node body.
///
/// Draws `Part::ROW` (`WidgetState::Selected`) over `TableState.sel_rect`
/// independent of keyboard focus, with zero chassis rows and one reserve per
/// table: the one selected slot's record is reserved at mount, so a selection
/// never grows the delta (the contract's MT-14 test 11 holds by
/// construction). Reads only `sel_rect` (which holds its slot's position)
/// and the window's base in `Paint`, and on a multi-select table the set
/// and the cursor (its row shows selected only while in the set), so moving
/// the selection repaints this node alone (a slot reads no look).
pub struct SelectionBody<S> {
    /// The row height and scale the snapped pitch was last made for, and
    /// the pitch.
    pitch: [f32; 3],
    _state: PhantomData<fn(&S)>,
}

impl<S: State> Body for SelectionBody<S> {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        c.constrain(c.max)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let props = rd.widget::<SelectionNode<S>>();
        let table = rd.field(props.table);
        let sel = *rd.local(table.sel_rect_local());
        if sel.slot == u16::MAX || sel.pos == FREE {
            return;
        }
        // On a multi-select table the cursor's row shows selected only
        // while it is in the set (a Command-click takes it out). The set
        // holds band 0's keys: a cursor in a ladder's other band shows as
        // on a single-select table.
        if props.multi {
            let picks = rd.local(table.picks_local());
            let cursor = *rd.local(table.cursor_local());
            if cursor.band == 0 && !cursor.key.is_some_and(|key| picks.contains(key)) {
                return;
            }
        }
        // The slot's box, as Rows places the slot (`slot_box`), from the
        // position the selection holds.
        let scale = cx.scale();
        if self.pitch[0].to_bits() != props.row_h.to_bits()
            || self.pitch[1].to_bits() != scale.to_bits()
        {
            self.pitch = [props.row_h, scale, snap_pitch(props.row_h, scale)];
        }
        let pitch = self.pitch[2];
        let base = *rd.local(table.list_ref().base_local());
        let y0 = pos_y(sel.pos, base, pitch);
        let y1 = y0 + pitch;
        if y0 >= size.height || y1 <= 0.0 {
            return;
        }
        let look = props.look;
        let recipe = look.recipe(rd, Part::ROW, Finish::Neutral);
        let _ = paint_part(
            cx,
            look,
            PartDraw::new(recipe, WidgetState::Selected, [0.0, y0, size.width, y1]),
        );
    }
}

// ---------------------------------------------------------------------------
// Table-owned hover & row-action recipe node (`Hover`)
// ---------------------------------------------------------------------------

struct HoverNode<S, R> {
    cols: &'static [Col],
    col_mask: u32,
    actions: &'static [RowAction],
    source: Source<S, R>,
    ink: InkFn<S, R>,
    figures: StyleId,
    text: StyleId,
    row_h: f32,
    scrollbar: bool,
}

impl<S, R> Clone for HoverNode<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for HoverNode<S, R> {}

impl<S, R> PartialEq for HoverNode<S, R> {
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.col_mask == other.col_mask
            && (std::ptr::eq(self.actions, other.actions) || self.actions == other.actions)
            && self.source == other.source
            && std::ptr::fn_addr_eq(self.ink, other.ink)
            && self.figures == other.figures
            && self.text == other.text
            && self.row_h.to_bits() == other.row_h.to_bits()
            && self.scrollbar == other.scrollbar
    }
}

const fn hover_action_quads(actions: &[RowAction]) -> u32 {
    let mut quads = 0_u32;
    let mut idx = 0;
    while idx < actions.len() {
        if let Some(g) = actions[idx].group {
            quads += Part::SEGMENT_GROUP_IN_ROW.cap();
            while idx < actions.len() {
                let same = match actions[idx].group {
                    Some(og) => og == g,
                    None => false,
                };
                if !same {
                    break;
                }
                quads += Part::GROUP_SEGMENT.cap();
                idx += 1;
            }
        } else {
            quads += Part::MICRO_KEY.cap();
            idx += 1;
        }
    }
    quads
}

impl<S: State, R: Send + 'static> Widget for HoverNode<S, R> {
    type Body = HoverBody<S, R>;

    fn spec(&self) -> MountSpec {
        let quads = Part::ROW.cap() + hover_action_quads(self.actions);
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE.records(KindId::Quad, quads),
            ..MountSpec::new(kinds::HOVER).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> HoverBody<S, R> {
        HoverBody {
            tracks: StdCell::new(TrackCache::EMPTY),
            _marker: PhantomData,
        }
    }
}

/// Table-owned hover node body (public only so tests can find the node).
///
/// Draws `Part::ROW` (`Hover` / `Pressed`) over `TableState.hover_rect` plus
/// `Part::MICRO_KEY` and `Part::SEGMENT_GROUP_IN_ROW` / `Part::GROUP_SEGMENT`
/// recipes for the hovered row's actions, with zero chassis rows. Moving the
/// pointer across slots or action keys repaints this node alone and zero
/// `SlotRow`s. A table with row actions also reads the hovered row's ink, to
/// draw no keys on a blank row: that node then repaints on the hovered row's
/// ticks too.
#[doc(hidden)]
pub struct HoverBody<S, R> {
    tracks: StdCell<TrackCache>,
    _marker: PhantomData<fn(&S, &R)>,
}

impl<S: State, R: Send + 'static> Body for HoverBody<S, R> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let props = rd.widget::<HoverNode<S, R>>();
        let c = cx.constraints();
        let size = c.constrain(c.max);
        // Only the action keys are drawn here, right-anchored in the row
        // Rows sizes, so the columns' widths move nothing: none is read.
        let tracks = compute_tracks_masked(
            cx,
            props.cols,
            props.col_mask,
            &[0; COL_IDS],
            props.actions,
            props.figures,
            props.text,
            LineFit::row(props.row_h),
            Gutter::new(props.scrollbar, || props.look.scroll_metrics(rd)),
            size.width,
            // The keys sit where a pinned slot draws them too.
            Pane::Whole,
        );
        self.tracks.set(tracks);
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let props = rd.widget::<HoverNode<S, R>>();
        let state = rd.state(props.source.table.state());
        let table = props.source.table.get(state);
        let hover = *rd.local(table.hover_rect_local());
        if hover.slot == u16::MAX {
            return;
        }

        // The slot's box, as Rows places the slot.
        let Some([y0, y1]) = slot_box(rd, table, hover.slot, props.row_h, cx.scale()) else {
            return;
        };
        if y0 >= size.height || y1 <= 0.0 {
            return;
        }

        let look = props.look;
        let row_state = if hover.pressed {
            WidgetState::Pressed
        } else {
            WidgetState::Hover
        };
        let row_recipe = look.recipe(rd, Part::ROW, Finish::Neutral);
        let _ = paint_part(
            cx,
            look,
            PartDraw::new(row_recipe, row_state, [0.0, y0, size.width, y1]),
        );

        // Draw row-action recipes only on the hovered row (zero per-cell
        // shadows on non-hovered ticking slots), and not while it is blank:
        // its ink is read now, so a row that turns blank, or stops being
        // blank, under a still pointer redraws its keys at once.
        let actions = self.tracks.get_mut().actions_slice();
        if actions.is_empty() {
            return;
        }
        let Some(slot_cell) = table.slots_slice().get(usize::from(hover.slot)) else {
            return;
        };
        let key = rd.local(slot_cell).keys[usize::from(hover.band.min(1))];
        if key == NO_KEY {
            return;
        }
        let row = rd.local(props.source.row_cell(state, hover.slot, key));
        if (props.ink)(rd, state, row).level == Level::Blank {
            return;
        }
        let pad_y = if props.row_h >= 6.0 { 1.0 } else { 0.0 };
        let ay0 = y0 + pad_y;
        let ay1 = y1 - pad_y;

        let mut idx = 0;
        while idx < actions.len() {
            if let Some(group_id) = actions[idx].group {
                let start = idx;
                while idx < actions.len() && actions[idx].group == Some(group_id) {
                    idx += 1;
                }
                let end = idx;
                let gx0 = actions[start].x0;
                let gx1 = actions[end - 1].x1;
                if gx1 > gx0 {
                    let cushion = look.recipe(rd, Part::SEGMENT_GROUP_IN_ROW, Finish::Neutral);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(cushion, WidgetState::Idle, [gx0, ay0, gx1, ay1]),
                    );
                }
                let run_len = end - start;
                for (offset, act) in actions[start..end].iter().enumerate() {
                    if act.x1 <= act.x0 {
                        continue;
                    }
                    let pos = if run_len == 1 {
                        Position::Only
                    } else if offset == 0 {
                        Position::First
                    } else if offset + 1 == run_len {
                        Position::Last
                    } else {
                        Position::Middle
                    };
                    let state = if hover.action == Some(act.id) {
                        if hover.pressed {
                            WidgetState::Pressed
                        } else {
                            WidgetState::Hover
                        }
                    } else {
                        WidgetState::Idle
                    };
                    let seg_recipe = look.recipe(rd, Part::GROUP_SEGMENT, act.finish);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(seg_recipe, state, [act.x0, ay0, act.x1, ay1])
                            .run(pos, Axis::Row),
                    );
                }
            } else {
                let act = &actions[idx];
                if act.x1 > act.x0 {
                    let state = if hover.action == Some(act.id) {
                        if hover.pressed {
                            WidgetState::Pressed
                        } else {
                            WidgetState::Hover
                        }
                    } else {
                        WidgetState::Idle
                    };
                    let key_recipe = look.recipe(rd, Part::MICRO_KEY, act.finish);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(key_recipe, state, [act.x0, ay0, act.x1, ay1]),
                    );
                }
                idx += 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Per-slot row node (`SlotRow`)
// ---------------------------------------------------------------------------

struct SlotRow<S, R, P, A, RA, SE> {
    slot: u16,
    cols: &'static [Col],
    col_mask: u32,
    actions: &'static [RowAction],
    source: Source<S, R>,
    cell: CellFn<R>,
    ink: InkFn<S, R>,
    words: &'static [&'static str],
    texts: TextsFn<S>,
    figures: StyleId,
    text: StyleId,
    row_h: f32,
    alerts: bool,
    scrollbar: bool,
    on_pick: P,
    on_select: SE,
    on_activate: A,
    on_action: RA,
    /// The columns it draws: a split table's row is two slot nodes.
    pane: Pane,
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SE: Copy> Clone for SlotRow<S, R, P, A, RA, SE> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R, P: Copy, A: Copy, RA: Copy, SE: Copy> Copy for SlotRow<S, R, P, A, RA, SE> {}

impl<S, R, P: PartialEq, A: PartialEq, RA: PartialEq, SE: PartialEq> PartialEq
    for SlotRow<S, R, P, A, RA, SE>
{
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot
            && (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.col_mask == other.col_mask
            && (std::ptr::eq(self.actions, other.actions) || self.actions == other.actions)
            && self.source == other.source
            && std::ptr::fn_addr_eq(self.cell, other.cell)
            && std::ptr::fn_addr_eq(self.ink, other.ink)
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && std::ptr::fn_addr_eq(self.texts, other.texts)
            && self.figures == other.figures
            && self.text == other.text
            && self.row_h.to_bits() == other.row_h.to_bits()
            && self.alerts == other.alerts
            && self.scrollbar == other.scrollbar
            && self.on_pick == other.on_pick
            && self.on_select == other.on_select
            && self.on_activate == other.on_activate
            && self.on_action == other.on_action
            && self.pane == other.pane
    }
}

impl<S, R, P, A, RA, SE> Widget for SlotRow<S, R, P, A, RA, SE>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    type Body = SlotRowBody<S, R, P, A, RA, SE>;

    fn spec(&self) -> MountSpec {
        // Reserve for 3 marks (tint, stale edge, pivot edge) plus optional
        // alert fill and every column's figures/text + action labels, constant
        // across states (MT-D3 §3.11). A split row's scrolled half draws its
        // columns' figures and text alone.
        let quads = if self.pane == Pane::Main {
            0
        } else {
            3 * Part::ROW_MARK.cap() + u32::from(self.alerts)
        };
        let max_word: u32 = self
            .words
            .iter()
            .map(|w| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "static words are short labels"
                )]
                {
                    w.len() as u32
                }
            })
            .max()
            .unwrap_or(0);
        let col_glyphs: u32 = self
            .cols
            .iter()
            .enumerate()
            .filter(|&(place, _)| in_pane(self.pane, place))
            .map(|(_, c)| u32::from(c.chars).max(24).max(max_word))
            .sum();
        let action_glyphs: u32 = self
            .actions
            .iter()
            .map(|a| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "static action labels are short strings"
                )]
                {
                    a.label.len() as u32
                }
            })
            .sum();
        let mut flags = NodeFlags::POINTER;
        if self.alerts {
            flags |= NodeFlags::WAKES;
        }
        MountSpec {
            flags,
            reserve: RecordReserve::NONE
                .records(KindId::Quad, quads)
                .glyph_run(col_glyphs + action_glyphs),
            // A segment root: its records are in its own units, so a slot
            // that only moves (a shift, a re-sort, an insert above) has its
            // origin row rewritten and does not paint (design 1.5 §3.5).
            ..MountSpec::new(kinds::SLOT_ROW).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        }
    }

    fn make() -> SlotRowBody<S, R, P, A, RA, SE> {
        SlotRowBody {
            tracks: StdCell::new(TrackCache::EMPTY),
            last_level: Level::Live,
            last_key: NO_KEY,
            pressed: None,
            last_click: None,
            _marker: PhantomData,
        }
    }
}

/// A primary press waiting for its click: the table and key it bound.
struct PendingPress<S> {
    table: kui_core::phase::Lens<S, TableState>,
    key: u32,
    band: u8,
    col: u8,
    action: Option<u8>,
    stamp: Stamp,
}

impl<S> Clone for PendingPress<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for PendingPress<S> {}

/// A click waiting for its second: the table, key and band it bound.
type LastClick<S> = (kui_core::phase::Lens<S, TableState>, u32, u8);

/// Painted body of a single mounted table slot.
///
/// `Measure` computes fixed column and action tracks once per width/tier/style
/// without ever reading any row cell, `slots[i]`, or `count`. `Paint` reads
/// `slots[i]`, `row(key)`, and `ink`, draws opt-in alert fills and stale marks,
/// calls `cell` unless [`Level::Blank`], and draws flat ink-only action labels
/// with zero heap allocations on ticks. It does not read the slot's
/// [`crate::SlotLook`]: no look bit is drawn on a row yet, so a selection
/// repaints no slot.
pub struct SlotRowBody<S, R, P = (), A = (), RA = (), SE = ()> {
    tracks: StdCell<TrackCache>,
    last_level: Level,
    /// The key whose row the last Paint drew ([`NO_KEY`] for none).
    last_key: RowKey,
    pressed: Option<PendingPress<S>>,
    last_click: Option<LastClick<S>>,
    _marker: TableMarker<S, R, P, A, RA, SE>,
}

impl<S, R, P, A, RA, SE> SlotRowBody<S, R, P, A, RA, SE> {
    /// The [`Level`] painted on this slot's most recent `Paint` (for tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn last_level(&self) -> Level {
        self.last_level
    }

    /// The key whose row this slot's most recent `Paint` drew ([`NO_KEY`]
    /// for none), for tests that check what the glass shows.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn last_key(&self) -> RowKey {
        self.last_key
    }

    /// The box `[x0, x1]` of the column at `place` in the table's columns,
    /// as this slot's last Measure laid it out; `None` for a column not
    /// shown (for tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn col_box(&self, place: u8) -> Option<[f32; 2]> {
        let tracks = self.tracks.get();
        tracks
            .as_slice()
            .iter()
            .find(|track| track.col_idx == place)
            .map(|track| [track.x0, track.x1])
    }
}

impl<S, R, P, A, RA, SE> SlotRowBody<S, R, P, A, RA, SE>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    /// Hover `slot` with the action key `under` the pointer. The pressed
    /// look is the hover rect's own bit (set on a down, cleared on an up or
    /// by `release`), not this body's pending press, which a press that
    /// gets no click leaves behind; while pressed, only the key the press
    /// bound shows, and only when it is under the pointer.
    fn set_slot_hover(
        &mut self,
        cx: &mut EventCx<'_>,
        table_lens: kui_core::phase::Lens<S, TableState>,
        slot: u16,
        under: Option<u8>,
        release: bool,
        update_pointer: bool,
    ) {
        let bound = self
            .pressed
            .filter(|p| p.table == table_lens)
            .map(|p| p.action);
        cx.update(table_lens.state(), |s, marks| {
            let st = table_lens.get_mut(s);
            if update_pointer {
                st.set_pointer_slot(slot);
            }
            let key = st.slot_key_current(slot, 0);
            if key != NO_KEY {
                let cur = st.hover_current();
                let pressed = !release && cur.slot == slot && cur.pressed;
                let action = if pressed {
                    under.filter(|&a| bound == Some(Some(a)))
                } else {
                    under
                };
                st.set_hover(
                    marks,
                    SlotRect {
                        slot,
                        band: 0,
                        pressed,
                        action,
                        pos: FREE,
                    },
                );
            } else {
                st.clear_hover_if_slot(marks, slot);
            }
        });
    }

    fn handle_primary_down(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Source<S, R>,
        (slot, at_x): (u16, f32),
        modifiers: Modifiers,
        (on_pick, on_select): (P, SE),
    ) -> Handled {
        let table_lens = source.table;
        // A down starts a new press: drop one a press that got no click left
        // (a chord, a long press).
        self.pressed = None;
        let is_blank = self.last_level == Level::Blank;
        // The scrollbar's zone at the right edge is its grip's while the bar
        // shows (kui-widgets' scroll grips), so no press there reaches a row.
        let tracks = self.tracks.get_mut();
        let action = tracks.action_at(at_x);
        let col = tracks.col_at(at_x);
        let stamp = cx.stamp();
        let mut picked: Option<Cursor> = None;
        let mut selected: Option<Cursor> = None;
        let mut hit_key = NO_KEY;
        let last_key = self.last_key;
        let gesture = gesture_of(modifiers);
        cx.update(table_lens.state(), |s, marks| {
            let st = table_lens.get_mut(s);
            st.set_pointer_slot(slot);
            // The press binds the row on glass: the key the slot last
            // painted, wherever a `set_rows` or a scroll in the same batch
            // has moved it since (design 1.5 §3.5), while it is among the
            // rows. A key gone from them binds nothing.
            let key = last_key;
            if key == NO_KEY || !st.holds_key(key) {
                return;
            }
            hit_key = key;
            let prev_cur = st.cursor_current();
            // The row is under the pointer: no reveal (a click near the
            // edge must not scroll another row under a still pointer).
            let _ = st.select_at(marks, Some(key), 0, false);
            let next_cur = st.cursor_current();
            if next_cur != prev_cur {
                picked = Some(next_cur);
            }
            // A multi-select table's set follows the click and its
            // modifiers (a single-select one's is the cursor).
            if st.pick(marks, key, gesture, prev_cur) {
                selected = Some(next_cur);
            }
            // The pressed look goes on the slot while it still shows the
            // key; one that moved on shows it once the pointer moves.
            if st.slot_key_current(slot, 0) == key {
                st.set_hover(
                    marks,
                    SlotRect {
                        slot,
                        band: 0,
                        pressed: true,
                        action,
                        pos: FREE,
                    },
                );
            }
            // A fed table's watch may have let the old cursor's row go.
            source.settle(s, marks);
        });
        if hit_key == NO_KEY {
            self.last_click = None;
            return Handled::No;
        }
        if is_blank {
            // Blank rows select on down but never fire micro keys or
            // activate, and a double click cannot start on one.
            self.last_click = None;
        } else {
            self.pressed = Some(PendingPress {
                table: table_lens,
                key: hit_key,
                band: 0,
                col,
                action,
                stamp,
            });
        }
        if let Some(cursor) = picked {
            on_pick.fire(
                cx.lease(),
                Picked {
                    cursor,
                    by: By::Pointer,
                },
            );
        }
        if let Some(cursor) = selected {
            on_select.fire(
                cx.lease(),
                Selected {
                    cursor,
                    by: By::Pointer,
                },
            );
        }
        Handled::Yes
    }

    fn handle_primary_click(
        &mut self,
        cx: &mut EventCx<'_>,
        props: SlotRow<S, R, P, A, RA, SE>,
        at_x: f32,
        count: u32,
    ) -> Handled {
        let Some(press) = self.pressed.take() else {
            self.last_click = None;
            return Handled::No;
        };
        if self.last_level == Level::Blank {
            self.last_click = None;
            return Handled::No;
        }
        let table_lens = props.source.table;
        // The table may show another source since the down: its keys are
        // another table's, so the press fires nothing.
        if press.table != table_lens {
            self.last_click = None;
            return Handled::Yes;
        }
        let mut current_key = NO_KEY;
        cx.update(table_lens.state(), |s, _| {
            current_key = table_lens
                .get_mut(s)
                .slot_key_current(props.slot, press.band);
        });
        // Press binds to its key: if `set_rows` put another key here before
        // release, fire nothing (MT-D3 §3.6).
        if current_key == NO_KEY || current_key != press.key {
            self.last_click = None;
            return Handled::Yes;
        }
        if let Some(action_id) = press.action {
            self.last_click = None;
            if self.tracks.get_mut().action_at(at_x) == Some(action_id) {
                props.on_action.fire(
                    cx.lease(),
                    RowAct {
                        key: press.key,
                        action: action_id,
                        stamp: press.stamp,
                    },
                );
            }
            return Handled::Yes;
        }
        // Row body click: double click activates only when both downs bound
        // the exact same `(key, band)` (MT-D3 §3.6).
        if count >= 2 && self.last_click == Some((table_lens, press.key, press.band)) {
            self.last_click = None;
            props.on_activate.fire(
                cx.lease(),
                RowHit {
                    key: press.key,
                    band: press.band,
                    col: press.col,
                    stamp: press.stamp,
                },
            );
        } else {
            self.last_click = Some((table_lens, press.key, press.band));
        }
        Handled::Yes
    }
}

impl<S, R, P, A, RA, SE> Body for SlotRowBody<S, R, P, A, RA, SE>
where
    S: State,
    R: Send + 'static,
    P: TableAction<Picked>,
    SE: TableAction<Selected>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let props = rd.widget::<SlotRow<S, R, P, A, RA, SE>>();
        let c = cx.constraints();
        let widths = rd.local(rd.field(props.source.table).widths_local());
        let tracks = compute_tracks_masked(
            cx,
            props.cols,
            props.col_mask,
            widths,
            props.actions,
            props.figures,
            props.text,
            LineFit::row(props.row_h),
            Gutter::new(props.scrollbar, || props.look.scroll_metrics(rd)),
            c.max.width,
            props.pane,
        );
        self.tracks.set(tracks);
        c.constrain(Size::new(tracks.total_width, props.row_h))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            // Nothing drawn: `Enter` has no painted row to activate here.
            self.last_key = NO_KEY;
            return;
        }
        let props = rd.widget::<SlotRow<S, R, P, A, RA, SE>>();
        let look = props.look;
        let state = rd.state(props.source.table.state());
        let table = props.source.table.get(state);
        // The cells sit where Measure laid the columns out: a width a resize
        // wrote measures the slot again and, though its size stays, paints
        // it again.
        let _ = rd.local(table.widths_local());
        let slot_idx = usize::from(props.slot);
        let slot = *rd.local(&table.slots_slice()[slot_idx]);

        let anchor_y = 0.5 * size.height;
        let tracks = self.tracks.get_mut();
        let stale_paint = look.paint(role_token(Role::StaleInk));
        let muted_paint = look.paint(role_token(Role::MutedInk));
        let overflow_paint = look.paint(role_token(Role::OverflowInk));

        let key = slot.keys[0];
        if key == NO_KEY {
            self.last_level = Level::Live;
            self.last_key = NO_KEY;
            // The head cell is column 0's: a tier that hides column 0
            // hides it.
            if slot.head != Cell::Empty
                && let Some(track) = tracks.as_slice().first().filter(|t| t.col_idx == 0)
            {
                let ref_text = match slot.head {
                    Cell::Ref(id, _) => (props.texts)(state, id),
                    _ => "",
                };
                paint_cell(
                    cx,
                    look,
                    slot.head,
                    Level::Live,
                    track,
                    anchor_y,
                    props.words,
                    ref_text,
                    props.figures,
                    props.text,
                    muted_paint,
                    stale_paint,
                    overflow_paint,
                );
            }
            return;
        }

        let row = rd.local(props.source.row_cell(state, props.slot, key));
        let row_ink = (props.ink)(rd, state, row);
        self.last_level = row_ink.level;
        self.last_key = key;

        // Opt-in row alert fill (MT-D3 §3.8): flat translucent Role::Alert
        // fill painted above table-owned hover/selection nodes and beneath
        // figures, with one wake at `deadline` (1 Paint on, 1 off, works under
        // Reduce Motion). A split row's pinned half spans the row and draws
        // it, and the stale mark, under the scrolled half's figures.
        if let Some(deadline) = row_ink.alert_until.filter(|_| props.pane != Pane::Main) {
            debug_assert!(
                props.alerts,
                "ink returned alert_until on a table built without .alerts(true)"
            );
            if props.alerts && cx.sample_time() < deadline {
                cx.fill_rect(
                    [0.0, 0.0, size.width, size.height],
                    look.paint(role_token(Role::Alert)),
                );
                cx.repaint_at(deadline);
            }
        }

        // Stale row leading edge mark (MT-D3 §3.8, §3.11).
        if row_ink.level == Level::Stale && props.pane != Pane::Main {
            paint_row_mark(rd, cx, look, size.height);
        }

        let has_head = slot.head != Cell::Empty;
        for track in tracks.as_slice() {
            // The head cell is column 0's, so it shows only while a tier
            // keeps column 0; the first visible column otherwise draws the
            // row's own cell.
            let (cell, cell_level) = if track.col_idx == 0 && has_head {
                // Head cell comes from structure, never from the row; kept on Blank.
                let head_level = if row_ink.level == Level::Blank {
                    Level::Live
                } else {
                    row_ink.level
                };
                (slot.head, head_level)
            } else if row_ink.level == Level::Blank {
                // Blank: draw "—" in every row-sourced column without calling `cell`.
                (Cell::Dash, Level::Blank)
            } else {
                ((props.cell)(row, track.id), row_ink.level)
            };

            let ref_text = match cell {
                Cell::Ref(id, _) => (props.texts)(state, id),
                _ => "",
            };
            paint_cell(
                cx,
                look,
                cell,
                cell_level,
                track,
                anchor_y,
                props.words,
                ref_text,
                props.figures,
                props.text,
                muted_paint,
                stale_paint,
                overflow_paint,
            );
        }

        // Flat ink-only action labels on live non-blank rows (zero MICRO_KEY
        // recipes or shadows on non-hovered ticking slots; Hover draws the
        // recipes beneath these labels on the hovered row).
        if row_ink.level != Level::Blank && !tracks.actions_slice().is_empty() {
            let act_ink = match row_ink.level {
                Level::Live => look.paint(kui_widgets::Tone::Plain.ink()),
                Level::Muted => muted_paint,
                Level::Stale | Level::Blank => stale_paint,
            };
            let center = Align2::new(Align::Center, Align::Center);
            for act in tracks.actions_slice() {
                if !act.label.is_empty() {
                    cx.text_str_within(
                        [act.center_x(), anchor_y],
                        act.label,
                        props.text,
                        act.width(),
                        center,
                        act_ink,
                    );
                }
            }
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(props) = cx.widget::<SlotRow<S, R, P, A, RA, SE>>() else {
            return Handled::No;
        };
        let props = *props;
        let slot = props.slot;
        let table_lens = props.source.table;
        let on_pick = props.on_pick;

        match *event {
            Event::Enter => {
                self.set_slot_hover(cx, table_lens, slot, None, false, true);
                Handled::No
            }
            Event::Move { at } => {
                let action = self.tracks.get_mut().action_at(at.x);
                self.set_slot_hover(cx, table_lens, slot, action, false, true);
                Handled::No
            }
            Event::Leave => {
                self.pressed = None;
                cx.update(table_lens.state(), |s, marks| {
                    let st = table_lens.get_mut(s);
                    st.clear_pointer_slot(slot);
                    st.clear_hover_if_slot(marks, slot);
                });
                Handled::No
            }
            Event::Cancel | Event::DragStart { .. } | Event::LongPress { .. } => {
                self.pressed = None;
                cx.update(table_lens.state(), |s, marks| {
                    table_lens
                        .get_mut(s)
                        .clear_hover_pressed_if_slot(marks, slot);
                });
                Handled::No
            }
            Event::Down {
                button: PointerButton::Primary,
                at,
                modifiers,
            } => self.handle_primary_down(
                cx,
                props.source,
                (slot, at.x),
                modifiers,
                (on_pick, props.on_select),
            ),
            Event::Up {
                button: PointerButton::Primary,
                at,
                ..
            } => {
                let action = self.tracks.get_mut().action_at(at.x);
                self.set_slot_hover(cx, table_lens, slot, action, true, false);
                Handled::Yes
            }
            Event::Click {
                button: PointerButton::Primary,
                at,
                count,
                ..
            } => self.handle_primary_click(cx, *props, at.x, count),
            _ => Handled::No,
        }
    }
}

// ---------------------------------------------------------------------------
// Totals row node (`Totals`)
// ---------------------------------------------------------------------------

/// The fewest glyphs a totals row keeps for its label: a new label up to
/// that long (with its ellipsis) keeps the node, and its reserve, as they
/// are.
const TOTALS_LABEL_GLYPHS: u32 = 64;

struct TotalsNode<S> {
    cols: &'static [Col],
    col_mask: u32,
    actions: &'static [RowAction],
    table: kui_core::phase::Lens<S, TableState>,
    totals: Totals,
    words: &'static [&'static str],
    texts: TextsFn<S>,
    figures: StyleId,
    text: StyleId,
    row_h: f32,
    scrollbar: bool,
    /// The columns it lays out: a split table has two totals rows.
    pane: Pane,
}

impl<S> Clone for TotalsNode<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for TotalsNode<S> {}

impl<S> PartialEq for TotalsNode<S> {
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.col_mask == other.col_mask
            && (std::ptr::eq(self.actions, other.actions) || self.actions == other.actions)
            && self.table == other.table
            && self.totals == other.totals
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && std::ptr::fn_addr_eq(self.texts, other.texts)
            && self.figures == other.figures
            && self.text == other.text
            && self.row_h.to_bits() == other.row_h.to_bits()
            && self.scrollbar == other.scrollbar
            && self.pane == other.pane
    }
}

impl<S: State> Widget for TotalsNode<S> {
    type Body = TotalsBody<S>;

    fn spec(&self) -> MountSpec {
        // A row's cells' glyphs, as a slot reserves them, and the label's.
        let max_word: u32 = self
            .words
            .iter()
            .map(|w| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "static words are short labels"
                )]
                {
                    w.len() as u32
                }
            })
            .max()
            .unwrap_or(0);
        // A sum is any figure up to an `i128`: a wide one, grouped, runs to
        // `MAX_NUM_BYTES` glyphs, and a pinned table's other columns widen
        // with no cap, so each column reserves that many (one node).
        let per_col = u32::from(MAX_CHARS).max(max_word);
        let col_glyphs: u32 = self
            .cols
            .iter()
            .enumerate()
            .filter(|&(place, _)| in_pane(self.pane, place))
            .map(|_| per_col)
            .sum();
        // A label cut with an ellipsis draws up to 2 glyphs more than its
        // bytes. A split table's scrolled totals draw no label and no fill
        // (the pinned row's spans the table).
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the label is a short static string"
        )]
        let label_glyphs = if self.pane == Pane::Main {
            0
        } else {
            (self.totals.label.len() as u32 + 2).max(TOTALS_LABEL_GLYPHS)
        };
        let quads = u32::from(self.pane != Pane::Main);
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE
                .records(KindId::Quad, quads)
                .glyph_run(col_glyphs + label_glyphs),
            // A segment root, as a slot: a table that grows taller moves it
            // by its origin row, with no Paint.
            ..MountSpec::new(kinds::TOTALS).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        }
    }

    fn make() -> TotalsBody<S> {
        TotalsBody {
            tracks: StdCell::new(TrackCache::EMPTY),
            #[cfg(any(test, feature = "testing"))]
            painted: [0; kui_data::MAX_TOTALS],
            _state: PhantomData,
        }
    }
}

/// The totals row pinned under a table's rows ([`Table::totals`]).
///
/// `Measure` lays the columns out as the head and the slots do (one track
/// function, from the same widths), and shapes the label. `Paint` reads the
/// sums and the widths only: the label in the first column shown, and each
/// other column's cell from [`Totals::cell`], drawn as a slot draws its
/// cells. A change of a sum repaints this node alone; nothing else a frame
/// changes reaches it.
pub struct TotalsBody<S> {
    tracks: StdCell<TrackCache>,
    /// The sums the last Paint drew (for tests).
    #[cfg(any(test, feature = "testing"))]
    painted: [i128; kui_data::MAX_TOTALS],
    _state: PhantomData<fn(&S)>,
}

impl<S> TotalsBody<S> {
    /// The sums this row's most recent `Paint` drew (for tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn painted(&self) -> [i128; kui_data::MAX_TOTALS] {
        self.painted
    }

    /// The box `[x0, x1]` of the column at `place` in the table's columns,
    /// as the last Measure laid it out; `None` for a column not shown (for
    /// tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn col_box(&self, place: u8) -> Option<[f32; 2]> {
        let tracks = self.tracks.get();
        tracks
            .as_slice()
            .iter()
            .find(|track| track.col_idx == place)
            .map(|track| [track.x0, track.x1])
    }
}

impl<S: State> Body for TotalsBody<S> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let node = rd.widget::<TotalsNode<S>>();
        let c = cx.constraints();
        let widths = rd.local(rd.field(node.table).widths_local());
        let tracks = compute_tracks_masked(
            cx,
            node.cols,
            node.col_mask,
            widths,
            node.actions,
            node.figures,
            node.text,
            LineFit::row(node.row_h),
            Gutter::new(node.scrollbar, || node.look.scroll_metrics(rd)),
            c.max.width,
            node.pane,
        );
        preshape_words(cx, &tracks, node.words, node.text);
        // The label, shaped at its column's width, so Paint draws it from
        // the window's cache.
        if let Some(first) = tracks.as_slice().first()
            && node.pane != Pane::Main
            && !node.totals.label.is_empty()
        {
            let _ = cx.text_within(node.totals.label, node.text, first.inner_w);
        }
        self.tracks.set(tracks);
        c.constrain(Size::new(tracks.total_width, node.row_h))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let node = rd.widget::<TotalsNode<S>>();
        let look = node.look;
        let state = rd.state(node.table.state());
        let table = node.table.get(state);
        // The cells sit where Measure laid the columns out: a width a resize
        // wrote measures the row again and, though its size stays, paints
        // it again.
        let _ = rd.local(table.widths_local());
        let sums = *rd.local(table.totals_local());

        // A split table's scrolled totals draw their cells over the pinned
        // row's fill, which spans the table.
        let scrolled = node.pane == Pane::Main;
        if !scrolled {
            cx.fill_rect(
                [0.0, 0.0, size.width, size.height],
                look.paint(role_token(Role::TotalsBg)),
            );
        }
        let anchor_y = 0.5 * size.height;
        let tracks = self.tracks.get_mut();
        let stale_paint = look.paint(role_token(Role::StaleInk));
        let muted_paint = look.paint(role_token(Role::MutedInk));
        let overflow_paint = look.paint(role_token(Role::OverflowInk));
        let mut shown = tracks.as_slice().iter();
        // The label takes the first column shown; the cell fn is not
        // called for it. The scrolled totals start past it.
        if !scrolled
            && let Some(first) = shown.next()
            && !node.totals.label.is_empty()
        {
            cx.text_str_within(
                [first.anchor_x, anchor_y],
                node.totals.label,
                node.text,
                first.inner_w,
                Align2::new(first.align, Align::Center),
                look.paint(role_token(Role::TotalsLabel)),
            );
        }
        for track in shown {
            let cell = (node.totals.cell)(&sums, track.id);
            let ref_text = match cell {
                Cell::Ref(id, _) => (node.texts)(state, id),
                _ => "",
            };
            paint_cell(
                cx,
                look,
                cell,
                Level::Live,
                track,
                anchor_y,
                node.words,
                ref_text,
                node.figures,
                node.text,
                muted_paint,
                stale_paint,
                overflow_paint,
            );
        }
        #[cfg(any(test, feature = "testing"))]
        {
            self.painted = sums;
        }
    }
}

/// Whether the table is a multi-select one that takes keys.
fn is_multi<S: State, R, P, A, RA, SO, SE, RZ>(
    cx: &mut EventCx<'_>,
    table: &Table<S, R, P, A, RA, SO, SE, RZ>,
) -> bool {
    let lens = table.source.table;
    let lease: &Lease<'_> = cx.lease();
    !table.keys.is_empty()
        && lease
            .state(lens.state())
            .is_some_and(|s| lens.get(s).selection(lease) == Selection::Multi)
}

/// Command-A, or the Edit menu's Select All, on a focused table: a
/// multi-select one that takes keys selects every row it shows, with no
/// allocation, and fires `on_select` on a change; any other leaves it to
/// the nodes past it.
fn select_all<S: State, R, P, A, RA, SO, SE: TableAction<Selected>, RZ>(
    cx: &mut EventCx<'_>,
    table: Table<S, R, P, A, RA, SO, SE, RZ>,
) -> Handled {
    if !is_multi(cx, &table) {
        return Handled::No;
    }
    let lens = table.source.table;
    let mut selected = None;
    cx.update(lens.state(), |s, marks| {
        let st = lens.get_mut(s);
        if st.pick(marks, NO_KEY, Gesture::All, Cursor::default()) {
            selected = Some(st.cursor_current());
        }
    });
    if let Some(cursor) = selected {
        table.on_select.fire(
            cx.lease(),
            Selected {
                cursor,
                by: By::Key,
            },
        );
    }
    Handled::Yes
}

/// The platform's command key: Command on macOS, Control elsewhere.
const COMMAND: Modifiers = if cfg!(target_os = "macos") {
    Modifiers::SUPER
} else {
    Modifiers::CONTROL
};

/// What a click does to a multi-select table's set, by the modifiers
/// held: Shift a range from the anchor (joining the set with the command
/// key too), the command key alone a toggle, none the row alone.
const fn gesture_of(modifiers: Modifiers) -> Gesture {
    let shift = modifiers.contains(Modifiers::SHIFT);
    let command = modifiers.contains(COMMAND);
    match (shift, command) {
        (true, add) => Gesture::Range { add },
        (false, true) => Gesture::Toggle,
        (false, false) => Gesture::Only,
    }
}

/// A stale row's leading-edge mark, `height` tall: `ROW_MARK(Warning)` is
/// read only while a row is stale, so live and plain rows read no recipe.
#[inline]
fn paint_row_mark(
    rd: &Rd<'_, lane::Paint>,
    cx: &mut PaintCx<'_>,
    look: kui_widgets::Look,
    height: f32,
) {
    let recipe = look.recipe(rd, Part::ROW_MARK, Finish::Warning);
    let mark_w = recipe.layout.min.width;
    if mark_w > 0.0 {
        let _ = paint_part(
            cx,
            look,
            PartDraw::new(recipe, WidgetState::Idle, [0.0, 0.0, mark_w, height]),
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "hot paint leaf; keeps all pre-resolved paints in registers"
)]
#[inline]
fn paint_cell(
    cx: &mut PaintCx<'_>,
    look: kui_widgets::Look,
    cell: Cell,
    level: Level,
    track: &crate::tracks::ColTrack,
    anchor_y: f32,
    words: &[&str],
    ref_text: &str,
    figures: StyleId,
    text: StyleId,
    muted_paint: kui_records::Paint,
    stale_paint: kui_records::Paint,
    overflow_paint: kui_records::Paint,
) {
    let align = Align2::new(track.align, Align::Center);
    let at = [track.anchor_x, anchor_y];

    let ink_for = |tone: kui_widgets::Tone| match level {
        Level::Live => look.paint(tone.ink()),
        Level::Muted => muted_paint,
        Level::Stale | Level::Blank => stale_paint,
    };

    match cell {
        Cell::Num(num, tone) => {
            let buf = num.format();
            if buf.is_empty() {
                return;
            }
            let paint = ink_for(tone);
            let fits = buf.len() <= usize::from(track.chars)
                && cx.text_str_in_slot(at, buf.as_str(), figures, track.inner_w, align, paint);
            if !fits {
                let mark = mark_text(track.mark_chars);
                if !mark.is_empty() {
                    cx.text_str_unbounded(at, mark, figures, align, overflow_paint);
                }
            }
        }
        Cell::Word(word_idx, tone) => {
            if let Some(&word) = words.get(usize::from(word_idx))
                && !word.is_empty()
            {
                cx.text_str_within(at, word, text, track.inner_w, align, ink_for(tone));
            }
        }
        Cell::Text(inline, tone) => {
            let s = inline.as_str();
            if !s.is_empty() {
                cx.text_str_within(at, s, text, track.inner_w, align, ink_for(tone));
            }
        }
        Cell::Ref(_, tone) => {
            if !ref_text.is_empty() {
                cx.text_str_within(at, ref_text, text, track.inner_w, align, ink_for(tone));
            }
        }
        Cell::Dash => {
            cx.text_str_within(at, DASH, text, track.inner_w, align, stale_paint);
        }
        Cell::Empty => {}
    }
}

/// The default [`Table::texts`]: it knows no id.
const fn no_texts<S>(_: &S, _: u32) -> &'static str {
    ""
}
