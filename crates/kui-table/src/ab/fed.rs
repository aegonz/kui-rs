//! The fed table's frames (design 1.5 §6.1): a table whose rows live
//! in a row table, ordered by a data worker, and show through one cell a
//! pool slot. The worker's loop body runs on the calling thread at mount
//! ([`kui_data::testing::Pump`]); each step's publication is one it made
//! then (two, applied by turns), so a step times the UI's apply and frame
//! alone.
//!
//! - [`DragLoad`]: `table/thumb_drag_100k_30x20`, a thumb drag to seeded
//!   random fractions over 100,000 rows, 30 rows of 20 columns in view;
//!   `table/thumb_drag_cold_100k` and `_1m`, a drag down through rows never
//!   shown, a window a frame; and `table/thumb_drag_text_100k`, the random
//!   drag with 2 `Ref` text columns of 100,000 names. Each frame re-keys
//!   the window's slots and builds and measures nothing.
//! - [`FlingLoad`]: `table/fling_100k_8col`, a fling over 100,000 rows in 8
//!   columns, 20,000 pt/s decaying at 165 Hz and turning at each end: the
//!   realized rows cover the viewport every frame.
//! - [`TicksLoad`]: `table/sorted_ticks_300`, 5 rows a frame (300 a second at
//!   60 Hz) change the sorted value, 2 of them in view, and the worker's
//!   publication for them applies: the position and the cursor's key never
//!   change. `table/sorted_ticks_300_cursor` is the same on a source that
//!   keeps the cursor's row in a cell of its own: the difference is that
//!   cell's standing cost, while no drained row is the cursor's.
//!   `table/sorted_ticks_300_cursor_ticking` puts the cursor on a ticking
//!   row in view: its row leaves the view and comes back by turns, so each
//!   frame moves the cursor's slot and copies its row into the cell.
//! - [`ResortLoad`]: `table/resort_apply_100k`, the apply of a full re-sort of
//!   100,000 rows, the direction flipping each frame: the position and the
//!   cursor's key never change.
//! - [`FedScrollLoad`]: `table/scroll_in_window_1m`, a scroll of a point
//!   inside the realized window of a fed table over 1,000,000 rows, which
//!   writes only the port's and its bar's rows.
//! - [`FedArrowLoad`]: `table/arrow_fed_100k`, an arrow key (`Source::nav`)
//!   on a fed table over 100,000 rows, the cursor walking inside the
//!   reveal's margin, so nothing scrolls: it repaints only the selection
//!   node.
//! - [`FedResizeLoad`]: `table/resize_drag_100k`, a column resize drag on
//!   a fed table over 100,000 rows (design 1.5 §9, test 33): each frame
//!   lays out and paints the head and the realized slots, never the rows.
//!   Its 16 widths repeat, so after the warm-up every shape is the cache's:
//!   it times the layout, not the shaping. `table/resize_drag_text_100k`
//!   drags a column of names in a point a frame, a width never seen
//!   before each frame, so each frame cuts the names in view anew and
//!   shapes each cut, and allocates (a name that fits keeps its shape).
//! - [`FedSelectLoad`]: `table/select_range_100k`, a Shift-click on a
//!   multi-select fed table over 100,000 rows that selects every row from
//!   the first: the set is the order's positions, as keys, and the frame
//!   repaints Rows' fills and the selection node, never a slot.
//! - [`PinnedScrollLoad`], [`PinnedDragLoad`] and [`CrossingLoad`]: the
//!   30-row scene of 20 columns on a table that pins its first column, 960
//!   points wide, so it splits: `table/hscroll_pinned`, a sideways wheel
//!   of a point, which moves the head's, the rows' and the totals row's
//!   ports in Props and paints nothing; `table/thumb_drag_100k_30x20_pinned`,
//!   the random thumb drag, each re-keyed row painting its two halves; and
//!   `table/pinned_crossing_pair`, the window widened until the columns fit
//!   and narrowed again, a rebuild each way, which allocates nothing once
//!   warm.
//! - [`TotalsFilterLoad`]: `table/totals_filter`, the apply of the worker's
//!   publications for two filters by turns on a table with a totals row:
//!   the count, the rows in view and the sums change each frame.

use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::{Capacity, Local, RowSlots, RowTable, RowTableTx};
use kui_core::inbox::{Inbox, Never};
use kui_core::input::{Button, Input, Modifiers, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Align, Axis};
use kui_core::node::NodeId;
use kui_core::numeric::Num;
use kui_core::phase::{
    BUILD, Config, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, Untracked,
    lane,
};
use kui_core::visits::Visits;
use kui_data::ab::{BLANK, Below, Columns, Rng, Row, VALUE};
use kui_data::testing::{Control, Pump, Turn};
use kui_data::{PubMsg, SortSpec};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, TextStyle};
use kui_widgets::list::BODY_ROWS;
use kui_widgets::{Component, ScrollAt, ScrollAxes, Theme, Ui};

use crate::fed::{FedParts, FedSource};
use crate::state::TableScroll;
use crate::tracks::MIN_COL_W;
use crate::{
    Cell, Col, Level, MAX_TOTALS, Nav, RowInk, Source, Table, TableBody, TableHeadBody, TableState,
    Tone, Totals, TotalsBody,
};

use super::wait_for_numeric;

/// A row's height in logical points.
const ROW_H: f32 = 20.0;
/// The rows a 30-row scene shows.
const SCENE_ROWS: u32 = 30;
/// A 30-row scene's viewport: the head and 30 rows.
const SCENE_H: u32 = 20 + 30 * 20;
/// A 30-row scene's pool: the window (30 rows, 2 overscan each side, a
/// 2-row step) and spares for the watched cursor row.
const SCENE_POOL: u16 = 40;
/// A cold drag's step: the rows in view and 3, so every row a frame shows
/// is new, and the 3,000 frames of a timed run (warm-up included) stay
/// below 100,000 rows without coming back to rows already shown.
const COLD_STEP: u32 = SCENE_ROWS + 3;
/// The small scene's pool and viewport (10 rows), as `ab::ScrollLoad`'s.
const SMALL_POOL: u16 = 24;
const SMALL_H: u32 = 220;
const SMALL_ROWS: u32 = 10;

/// What a slot shows while it waits for its key's row.
const WAITING: Row = Row {
    value: BLANK,
    amount: 0,
    group: 0,
    name: [0; 16],
};

kui_core::state! {
    struct Shelf {
        table: TableState,
        cells: Box<[Local<Row>]>,
        rows: Untracked<RowSlots<Row>>,
        /// The publication a step applies, by turns with the one shown.
        kept: Untracked<Option<PubMsg>>,
        /// Whether the inbox's apply keeps the publication it retires.
        keep: Untracked<bool>,
    }
}

static FED: FedSource<Shelf, Row> = FedSource::new(
    |s| &s.cells[..],
    |s| FedParts {
        table: &mut s.table,
        cells: &mut s.cells,
        slots: s.rows.get_mut(),
    },
    || WAITING,
);

/// [`FED`], the cursor's row kept in a cell of its own past the pool
/// ([`FedSource::with_cursor_cell`]): a scene of [`SCENE_POOL`] slots.
static FED_CURSOR: FedSource<Shelf, Row> = FedSource::<Shelf, Row>::new(
    |s| &s.cells[..],
    |s| FedParts {
        table: &mut s.table,
        cells: &mut s.cells,
        slots: s.rows.get_mut(),
    },
    || WAITING,
)
.with_cursor_cell(cursor_cell, SCENE_POOL as u32);

fn cursor_cell(s: &Shelf, at: u32) -> &Local<Row> {
    &s.cells[at as usize]
}

fn drained(s: &mut Shelf, marks: &mut Marks, slot: u32, row: &Row) {
    FED.drained(s, marks, slot, row);
}

fn drained_cursor(s: &mut Shelf, marks: &mut Marks, slot: u32, row: &Row) {
    FED_CURSOR.drained(s, marks, slot, row);
}

fn applied(s: &mut Shelf, marks: &mut Marks, msg: &mut PubMsg) {
    applied_by(&FED, s, marks, msg);
}

fn applied_cursor(s: &mut Shelf, marks: &mut Marks, msg: &mut PubMsg) {
    applied_by(&FED_CURSOR, s, marks, msg);
}

fn applied_by(fed: &FedSource<Shelf, Row>, s: &mut Shelf, marks: &mut Marks, msg: &mut PubMsg) {
    fed.apply(s, marks, msg);
    if *s.keep.get_mut() {
        *s.kept.get_mut() = Some(std::mem::take(msg));
        *s.keep.get_mut() = false;
    }
}

/// The columns a scene draws.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cols {
    /// 8 figures.
    Eight,
    /// 20 figures.
    Twenty,
    /// 18 figures and 2 `Ref` names.
    Text,
}

const fn col(id: u8, title: &'static str) -> Col {
    Col {
        id,
        title,
        chars: 7,
        align: Align::Max,
        priority: 0,
    }
}

static TITLES: [&str; 20] = [
    "C0", "C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8", "C9", "C10", "C11", "C12", "C13", "C14",
    "C15", "C16", "C17", "C18", "C19",
];

const fn cols<const N: usize>() -> [Col; N] {
    let mut out = [col(0, ""); N];
    let mut i = 0;
    while i < N {
        #[expect(clippy::cast_possible_truncation, reason = "at most 20 columns")]
        let id = i as u8;
        out[i] = col(id, TITLES[i]);
        i += 1;
    }
    out
}

static COLS_8: [Col; 8] = cols();
static COLS_20: [Col; 20] = cols();

/// The text scene's columns: 2 names, 14 characters wide, then 18 figures.
static COLS_TEXT: [Col; 20] = {
    let mut out = cols::<20>();
    out[0].chars = 14;
    out[1].chars = 14;
    out
};

/// Column `col`'s figure: the row's value, amount and group, then the value
/// shifted by the column (distinct digits a column).
#[inline(never)]
fn figure_cell(row: &Row, col: u8) -> Cell {
    if row.value == BLANK {
        return Cell::Empty;
    }
    let n = match col {
        0 => row.value,
        1 => row.amount,
        2 => i64::from(row.group),
        c => row.value.wrapping_mul(i64::from(c)) % 1_000_000,
    };
    Cell::Num(Num::int(n), Tone::Plain)
}

/// The text scene's cells: 2 names by id (the row's amount and value, each
/// below 100,000), then figures.
#[inline(never)]
fn text_cell(row: &Row, col: u8) -> Cell {
    if row.value == BLANK {
        return Cell::Empty;
    }
    #[expect(clippy::cast_possible_truncation, reason = "rem_euclid below 100,000")]
    let (first, second) = (
        row.amount.rem_euclid(NAMES) as u32,
        row.value.rem_euclid(NAMES) as u32,
    );
    match col {
        0 => Cell::Ref(first, Tone::Plain),
        1 => Cell::Ref(second, Tone::Muted),
        c => figure_cell(row, c),
    }
}

/// The names the text scene's ids name.
const NAMES: i64 = 100_000;

static NAME_TABLE: OnceLock<Box<[Box<str>]>> = OnceLock::new();

/// 100,000 distinct names of 8 to 13 letters, from a seed.
fn name_table() -> &'static [Box<str>] {
    NAME_TABLE.get_or_init(|| {
        let mut rng = Rng::new(0x6e61_6d65);
        (0..NAMES)
            .map(|i| {
                let len = 8 + rng.below(6);
                let mut s = String::with_capacity(20);
                for _ in 0..len {
                    #[expect(clippy::cast_possible_truncation, reason = "below 26")]
                    s.push(char::from(b'a' + rng.below(26) as u8));
                }
                let _ = write!(s, "{i:05}");
                s.into_boxed_str()
            })
            .collect()
    })
}

#[inline(never)]
fn texts(_s: &Shelf, id: u32) -> &str {
    name_table().get(id as usize).map_or("", |s| &**s)
}

#[inline(never)]
fn ink(_rd: &Rd<'_, lane::Paint>, _s: &Shelf, row: &Row) -> RowInk {
    RowInk {
        level: if row.value == BLANK {
            Level::Blank
        } else {
            Level::Live
        },
        alert_until: None,
    }
}

/// The totals row's cells: the amounts' sum under the amount, the values'
/// under the group, each cut to its low six digits as the rows' figures
/// are. A whole sum overflows the column's 7 characters, and every
/// overflow draws the same mark: a new sum would paint the same bytes,
/// which the painter's cutoff keeps from the frame's writes.
fn sums_cell(sums: &[i128; MAX_TOTALS], col: u8) -> Cell {
    let fit = |sum: i128| Cell::Num(Num::wide(sum % 1_000_000, 0), Tone::Plain);
    match col {
        1 => fit(sums[0]),
        2 => fit(sums[1]),
        _ => Cell::Empty,
    }
}

#[derive(PartialEq)]
struct Screen {
    source: Source<Shelf, Row>,
    cols: Cols,
    figures: kui_text::StyleId,
    text: kui_text::StyleId,
    resizable: bool,
    /// It pins its first column and shows a totals row.
    pinned: bool,
    /// It shows a totals row.
    totals: bool,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let table = match self.cols {
            Cols::Eight => Table::new(&COLS_8, self.source, figure_cell, ink),
            Cols::Twenty => Table::new(&COLS_20, self.source, figure_cell, ink),
            Cols::Text => Table::new(&COLS_TEXT, self.source, text_cell, ink).texts(texts),
        };
        let table = table
            .styles(self.figures, self.text)
            .resizable(self.resizable)
            .pinned(u8::from(self.pinned));
        if self.totals {
            ui.add(table.totals(Totals::new("Sum", sums_cell)));
        } else {
            ui.add(table);
        }
    }
}

/// What a [`Rig`]'s table does past showing its rows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Plain,
    /// Its head resizes its columns.
    Resizable,
    /// It selects many rows ([`TableState::multi_select`]).
    Multi,
    /// Its source keeps the cursor's row in a cell of its own
    /// ([`FED_CURSOR`]).
    Cursor,
    /// It pins its first column and shows a totals row.
    Pinned,
    /// It shows a totals row.
    Totals,
}

/// A mounted fed table and its worker's loop body.
struct Rig {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<Shelf>,
    fed: &'static FedSource<Shelf, Row>,
    source: Source<Shelf, Row>,
    tx: RowTableTx<Row>,
    pump: Pump<Columns>,
    control: Control<Columns>,
    /// The keys, in the order the rows were added, and their first rows.
    keys: Vec<u32>,
    rows: Vec<Row>,
    pool: u16,
    /// The window's base after the last frame, and whether that frame
    /// moved it.
    base: u32,
    rebased: bool,
    /// Rows' body after the last frame (the rows from the base, at most
    /// [`BODY_ROWS`]), and whether that frame changed it: near the end a
    /// rebase changes Rows' height.
    body: u32,
    reheight: bool,
    /// The box of Rows' selection and hover nodes after the last frame
    /// (its body, at least the pool, rounded up to 1,024 rows), and
    /// whether that frame changed it.
    span: u32,
    respan: bool,
    /// The frames that changed Rows' height and not the box.
    height_only: u32,
    /// The input queue [`Self::send`] hands the window, kept so a sent
    /// input allocates nothing once warm.
    pending: Pending,
}

impl Rig {
    /// Mount a `pool`-slot fed table over `count` seeded rows, drawing
    /// `cols`, in a `width` x `height` viewport; publish the worker's first
    /// order (by key) and wait for the figures' numeric table.
    fn new(
        theme: &Theme,
        fonts: Arc<FontLibrary>,
        count: u32,
        pool: u16,
        cols: Cols,
        size: (u32, u32),
    ) -> Self {
        Self::mount(theme, fonts, count, pool, cols, size, Mode::Plain)
    }

    /// [`Self::new`], the table resizable or multi-select by `mode`.
    fn mount(
        theme: &Theme,
        fonts: Arc<FontLibrary>,
        count: u32,
        pool: u16,
        cols: Cols,
        (width, height): (u32, u32),
        mode: Mode,
    ) -> Self {
        let cursor = mode == Mode::Cursor;
        assert!(
            !cursor || pool == SCENE_POOL,
            "the cursor's cell is past a scene's pool"
        );
        let fed = if cursor { &FED_CURSOR } else { &FED };
        let base = TextStyle::default().font_size(12.0).line_height(1.25);
        let mut declared = DeclaredStyles::new();
        let figures = declared.declare(&base.numeric().single_line());
        let text = declared.declare(&base.single_line());
        let config = Config {
            nodes: 4_096,
            rows: 64,
            text: Some(TextConfig::new(fonts, declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(width, height, 1.0);
        let (themes, state, tx, pump, control) = {
            let mut lease = unrooted.lease();
            let themes = theme.install(&mut lease);
            let table = RowTable::new(
                lease.changes(),
                Capacity::new(count + 1_024, count + 1_024),
                u32::from(pool),
            );
            let (inbox, out) = Inbox::new(lease.changes(), 3, Never);
            let slots = table.slots;
            let state = lease.insert_state(|cx| Shelf {
                table: {
                    let table = TableState::fed(cx, pool, ROW_H);
                    if mode == Mode::Multi {
                        table.multi_select(cx, count + 1_024)
                    } else {
                        table
                    }
                },
                cells: (0..pool + u16::from(cursor))
                    .map(|_| cx.local(WAITING))
                    .collect(),
                rows: Untracked::new(slots),
                kept: Untracked::new(None),
                keep: Untracked::new(false),
            });
            if cursor {
                lease.own_row_table(table.feed, state, drained_cursor);
                lease.own_inbox(inbox, state, applied_cursor);
            } else {
                lease.own_row_table(table.feed, state, drained);
                lease.own_inbox(inbox, state, applied);
            }
            let (pump, control) = Pump::new(table.worker, table.tx.clone(), Columns, out);
            (themes, state, table.tx, pump, control)
        };
        let source = Source::fed(Shelf::table(state), fed);
        let phases = unrooted.root(themes.root(Screen {
            source,
            cols,
            figures,
            text,
            resizable: mode == Mode::Resizable,
            pinned: mode == Mode::Pinned,
            totals: matches!(mode, Mode::Pinned | Mode::Totals),
        }));
        let mut rig = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            state,
            fed,
            source,
            tx,
            pump,
            control,
            keys: Vec::with_capacity(count as usize),
            rows: Vec::new(),
            pool,
            base: 0,
            rebased: false,
            body: 0,
            reheight: false,
            span: 0,
            respan: false,
            height_only: 0,
            pending: Pending::new(),
        };
        let mut rng = Rng::new(0x0074_6162_6c65);
        rig.rows = (0..count).map(|_| rng.row()).collect();
        rig.tx
            .extend(&rig.rows, &mut rig.keys)
            .expect("room for the rows");
        rig.phases.frame(true, &mut rig.delta);
        wait_for_numeric(&mut rig.phases, figures);
        rig.publish();
        rig
    }

    /// Run a frame; returns its visits.
    fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let v = self.phases.visits().since(before);
        let (window_base, count) = {
            let lease = self.phases.lease();
            let list = lease.state(self.state).expect("shelf").table.list_ref();
            (
                *list.base_local().get(&lease),
                *list.count_local().get(&lease),
            )
        };
        let body = count.saturating_sub(window_base).min(BODY_ROWS);
        let span = body
            .max(u32::from(self.pool))
            .max(1)
            .next_multiple_of(1_024)
            .min(BODY_ROWS);
        self.rebased = window_base != self.base;
        self.reheight = body != self.body;
        self.respan = span != self.span;
        self.height_only += u32::from(self.reheight && !self.respan);
        self.base = window_base;
        self.body = body;
        self.span = span;
        v
    }

    /// The worker's turns until it would wait, then a frame (which applies
    /// what it pushed), until it has nothing more to publish.
    fn publish(&mut self) {
        for _ in 0..8 {
            let before = self.pump.pushes();
            loop {
                match self.pump.turn(&mut |_| {}) {
                    Turn::Again => {}
                    Turn::Wait => break,
                    Turn::Exit => panic!("the worker ended"),
                }
            }
            self.frame();
            if self.pump.pushes() == before {
                return;
            }
        }
        panic!("the worker kept publishing");
    }

    /// As [`Self::publish`], keeping the publication the apply retires for
    /// the steps to apply by turns.
    fn publish_keeping(&mut self) {
        self.phases.lease().update(self.state, |s, _| {
            *s.keep.get_mut() = true;
        });
        self.publish();
        let kept = self.phases.lease().update(self.state, |s, _| {
            s.kept.get_mut().is_some() && !*s.keep.get_mut()
        });
        assert_eq!(kept, Some(true), "the apply kept the retired publication");
    }

    /// Apply the kept publication (the shown one is kept in its place).
    fn apply_kept(&mut self) {
        let fed = self.fed;
        self.phases.lease().update(self.state, |s, marks| {
            let mut msg = s.kept.get_mut().take().expect("a kept publication");
            fed.apply(s, marks, &mut msg);
            *s.kept.get_mut() = Some(msg);
        });
    }

    /// The box `[x0, x1]` of the column at `place`, as the head last laid
    /// it out.
    fn head_box(&self, place: u8) -> [f32; 2] {
        let head = super::find_body::<TableHeadBody<Shelf>>(&self.phases).expect("a head");
        self.phases
            .body::<TableHeadBody<Shelf>>(head)
            .and_then(|body| body.col_box(place))
            .expect("the column is shown")
    }

    /// Dispatch `input`: the handlers only, no frame.
    fn send(&mut self, input: Input) {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, Instant::now());
    }

    /// Scroll by `dy` points through the table's scroll adapter.
    fn scroll_by(&mut self, dy: f32) {
        let at = TableScroll(self.source);
        self.phases.lease().update(self.state, |s, marks| {
            let _ = at.scroll_by(s, marks, ScrollAxes::Vertical, [0.0, dy]);
        });
    }

    /// Drag the thumb to fraction `f`, as the bar's handler does.
    fn set_fraction(&mut self, f: f64) {
        let at = TableScroll(self.source);
        self.phases.lease().update(self.state, |s, marks| {
            at.set_fraction(s, marks, Axis::Column, f);
        });
    }

    /// Scroll to `row` and settle.
    fn scroll_to(&mut self, row: u32) {
        #[expect(clippy::cast_precision_loss, reason = "rows under 2^24")]
        self.scroll_by(row as f32 * ROW_H);
        self.frame();
        assert_eq!(self.top(), row, "the load scrolls to row {row}");
        self.frame();
    }

    /// Select `key` through the table's sugar, which settles, and settle.
    fn select(&mut self, key: u32) {
        let _ = self.source.select(&mut self.phases.lease(), Some(key), 0);
        self.frame();
    }

    /// Move the cursor as an arrow key does, through the table's sugar,
    /// which settles. No frame.
    fn nav(&mut self, verb: Nav) {
        let _ = self.source.nav(&mut self.phases.lease(), verb);
    }

    /// The top row.
    fn top(&mut self) -> u32 {
        let lease = self.phases.lease();
        lease
            .state(self.state)
            .expect("shelf")
            .table
            .pos(&lease)
            .row
    }

    /// The cursor's key.
    fn cursor(&mut self) -> Option<u32> {
        let lease = self.phases.lease();
        lease
            .state(self.state)
            .expect("shelf")
            .table
            .cursor(&lease)
            .key
    }

    /// The key at position `p` in the order shown.
    fn key_at(&mut self, p: u32) -> u32 {
        let lease = self.phases.lease();
        lease
            .state(self.state)
            .expect("shelf")
            .table
            .fed_key_at(&lease, p)
            .expect("a position in the order")
    }

    /// Key `key`'s first row.
    fn row_of(&self, key: u32) -> Row {
        let i = self
            .keys
            .iter()
            .position(|&k| k == key)
            .expect("a key added");
        self.rows[i]
    }

    /// Whether the realized rows cover the `rows` from the top row.
    fn covers(&mut self, rows: u32) -> bool {
        let lease = self.phases.lease();
        lease
            .state(self.state)
            .expect("shelf")
            .table
            .realized_covers(&lease, rows)
    }

    /// Assert each of the `rows` from the top row shows its key's newest
    /// row in its slot's cell: never the blank, never another key's. A
    /// check off the timed steps.
    fn assert_shown(&mut self, rows: u32, what: &str) {
        let top = self.top();
        for p in top..top + rows {
            let key = self.key_at(p);
            let newest = self.tx.get(key).expect("a live key");
            let lease = self.phases.lease();
            let parts = lease.state(self.state).expect("shelf");
            let slot = parts
                .table
                .slot_of(&lease, key)
                .unwrap_or_else(|| panic!("{what}: row {p} has no slot"));
            let in_cell = *parts.cells[usize::from(slot)].get(&lease);
            assert!(in_cell != WAITING, "{what}: row {p} shows the blank");
            assert!(in_cell == newest, "{what}: row {p} shows another row");
        }
    }

    /// Assert a frame that moved the rows built nothing and measured
    /// nothing but Rows when it moved the window's base, and painted at most
    /// every slot and Rows' fills, its bar and port. Near the end, where the
    /// rows from the base are fewer than [`BODY_ROWS`], a rebase can change
    /// Rows' height, which measures its parent too, and the box of its
    /// selection and hover nodes (the rows from the base, rounded up to
    /// 1,024), which measures both.
    fn assert_moved(&self, v: Visits, what: &str) {
        let measures =
            u64::from(self.rebased) + u64::from(self.reheight) + 2 * u64::from(self.respan);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE)],
            [0, measures],
            "{what} builds nothing and measures Rows on a rebase only (and its \
             parent when its height changes, its selection and hover nodes when \
             their box does)"
        );
        assert!(
            v.lane(PAINT) <= u64::from(self.pool) + 3,
            "{what}: {} Paints, past every slot and Rows, its bar and port",
            v.lane(PAINT)
        );
    }

    /// [`Self::assert_moved`] for a split table: each re-keyed row paints
    /// its two halves. The scrolled halves' pane reads no base, so a
    /// rebase measures as it does on a whole table.
    fn assert_split_moved(&self, v: Visits, what: &str) {
        let measures =
            u64::from(self.rebased) + u64::from(self.reheight) + 2 * u64::from(self.respan);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE)],
            [0, measures],
            "{what} builds nothing and measures as a whole table's frame does"
        );
        assert!(
            v.lane(PAINT) <= 2 * u64::from(self.pool) + 3,
            "{what}: {} Paints, past both halves of every slot and Rows, its bar and port",
            v.lane(PAINT)
        );
    }

    /// Whether the table is split into its panes.
    fn split(&self) -> bool {
        let table = super::find_body::<TableBody<Shelf, Row>>(&self.phases).expect("a table");
        self.phases
            .body::<TableBody<Shelf, Row>>(table)
            .expect("the table")
            .is_split()
    }

    /// The table's sideways offset and sums.
    fn sideways_and_totals(&mut self) -> (f32, [i128; MAX_TOTALS]) {
        let lease = self.phases.lease();
        let table = &lease.state(self.state).expect("shelf").table;
        (table.sideways(&lease), table.totals(&lease))
    }
}

/// A pinned table's width in the split scenes: under its 20 columns.
const SPLIT_W: u32 = 960;
/// A width its 20 columns fit in.
const WHOLE_W: u32 = 1_600;
/// Where the sideways scroll starts: room to scroll a point either way.
const SIDEWAYS_X: f32 = 40.0;

/// Mount the pinned 30-row scene of 20 columns over 100,000 rows, split.
fn split_rig(theme: &Theme, fonts: Arc<FontLibrary>) -> Rig {
    let size = (SPLIT_W, SCENE_H);
    let rig = Rig::mount(
        theme,
        fonts,
        100_000,
        SCENE_POOL,
        Cols::Twenty,
        size,
        Mode::Pinned,
    );
    assert!(rig.split(), "the pinned scene overflows its width");
    rig
}

/// A sideways wheel on a split table (see the module doc).
pub struct PinnedScrollLoad {
    rig: Rig,
    frame: u32,
}

impl PinnedScrollLoad {
    /// Mount the split scene, scroll it [`SIDEWAYS_X`] sideways and rest
    /// the pointer over its scrolled columns.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the table
    /// does not split.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let mut rig = split_rig(theme, fonts);
        rig.phases.lease().update(rig.state, |s, marks| {
            let _ = s.table.set_sideways(marks, SIDEWAYS_X);
        });
        let at = Point::new(600.0, 5.5 * ROW_H);
        rig.send(Input::Move {
            at,
            stamp: Stamp::at(Instant::now()),
        });
        let _ = rig.frame();
        assert_eq!(rig.sideways_and_totals().0, SIDEWAYS_X, "the scroll lands");
        Self { rig, frame: 0 }
    }

    /// One wheel of a point sideways (back and forth by turns), then the
    /// frame. Returns the frame's Props visits (3).
    ///
    /// # Panics
    ///
    /// If the frame ran any Build, Measure, Place or Paint visit, or did not
    /// write exactly the three ports' rows.
    #[inline]
    pub fn step(&mut self) -> u64 {
        let dx = if self.frame.is_multiple_of(2) {
            -1.0
        } else {
            1.0
        };
        self.frame = self.frame.wrapping_add(1);
        self.rig.send(Input::Wheel {
            delta: Point::new(dx, 0.0),
            phase: WheelPhase::None,
            stamp: Stamp::at(Instant::now()),
        });
        let v = self.rig.frame();
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
            [0; 4],
            "a sideways scroll runs no Build, Measure, Place or Paint"
        );
        assert_eq!(
            v.lane(PROPS),
            3,
            "the head's, the rows' and the totals' ports"
        );
        assert_eq!(self.rig.delta.rows().len(), 3, "the three ports' rows");
        v.lane(PROPS)
    }

    /// Assert the offset is where the wheels left it. Not timed.
    ///
    /// # Panics
    ///
    /// If it is not.
    pub fn assert_shown(&mut self) {
        let want = SIDEWAYS_X + f32::from(u8::from(self.frame % 2 == 1));
        assert_eq!(self.rig.sideways_and_totals().0, want, "the wheels move it");
    }
}

/// A thumb drag on a split table (see the module doc).
pub struct PinnedDragLoad {
    rig: Rig,
    rng: Rng,
}

impl PinnedDragLoad {
    /// Mount the split scene.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the table
    /// does not split.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self {
            rig: split_rig(theme, fonts),
            rng: Rng::new(0x6472_6167),
        }
    }

    /// One thumb move to a seeded random fraction, then the frame. Returns
    /// the frame's Paint visits.
    ///
    /// # Panics
    ///
    /// If the frame built or measured, or painted past both halves of
    /// every slot and Rows, or the realized rows do not cover the viewport.
    #[inline]
    pub fn step(&mut self) -> u64 {
        #[expect(clippy::cast_precision_loss, reason = "below 2^20")]
        let f = self.rng.below(1 << 20) as f64 / f64::from(1_u32 << 20);
        self.rig.set_fraction(f);
        let v = self.rig.frame();
        self.rig.assert_split_moved(v, "a pinned thumb drag");
        assert!(self.rig.covers(SCENE_ROWS), "a thumb drag shows every row");
        v.lane(PAINT)
    }

    /// Assert every row in view shows its key's newest row. Not timed.
    ///
    /// # Panics
    ///
    /// If one shows the blank or another key's row.
    pub fn assert_shown(&mut self) {
        self.rig.assert_shown(SCENE_ROWS, "a pinned thumb drag");
    }
}

/// A pinned table widened until its columns fit and narrowed again (see
/// the module doc).
pub struct CrossingLoad {
    rig: Rig,
    /// The table node, which a crossing keeps: found once, so a step's
    /// check walks no tree (a walk's stack would allocate).
    table: NodeId,
}

impl CrossingLoad {
    /// Mount the split scene.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the table
    /// does not split.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let rig = split_rig(theme, fonts);
        let table = super::find_body::<TableBody<Shelf, Row>>(&rig.phases).expect("a table");
        Self { rig, table }
    }

    /// The window widened, a frame, narrowed, a frame. Returns the two
    /// frames' Build visits.
    ///
    /// # Panics
    ///
    /// If the table is not whole after the first frame and split after the
    /// second.
    #[inline]
    pub fn step(&mut self) -> u64 {
        let mut builds = 0;
        for (width, split) in [(WHOLE_W, false), (SPLIT_W, true)] {
            self.rig.phases.set_viewport(width, SCENE_H, 1.0);
            builds += self.rig.frame().lane(BUILD);
            let shape = self
                .rig
                .phases
                .body::<TableBody<Shelf, Row>>(self.table)
                .expect("the table")
                .is_split();
            assert_eq!(shape, split, "{width} points wide");
        }
        builds
    }
}

/// The two filters [`TotalsFilterLoad`] applies by turns: the rows of the
/// lower 32 groups, and of the lower 16 (of 64).
const FILTERS: [Below; 2] = [Below(32), Below(16)];

/// A filter's apply on a table with a totals row (see the module doc).
pub struct TotalsFilterLoad {
    rig: Rig,
    /// The totals row.
    totals: NodeId,
    /// Each filter's sums.
    sums: [[i128; MAX_TOTALS]; 2],
    frame: u32,
}

impl TotalsFilterLoad {
    /// Mount 100,000 rows in 8 columns with a totals row, publish the two
    /// filters' orders, and keep the first's to apply by turns.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the two
    /// filters' sums draw alike.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let size = (960, SCENE_H);
        let mut rig = Rig::mount(
            theme,
            fonts,
            100_000,
            SCENE_POOL,
            Cols::Eight,
            size,
            Mode::Totals,
        );
        let mut sums = [[0; MAX_TOTALS]; 2];
        rig.control.set_query(Some(FILTERS[0]));
        rig.publish();
        sums[0] = rig.sideways_and_totals().1;
        rig.control.set_query(Some(FILTERS[1]));
        rig.publish_keeping();
        sums[1] = rig.sideways_and_totals().1;
        // The cells show each sum's low six digits (`sums_cell`).
        let drawn = |sums: &[i128; MAX_TOTALS]| [sums[0] % 1_000_000, sums[1] % 1_000_000];
        assert_ne!(
            drawn(&sums[0]),
            drawn(&sums[1]),
            "the filters' sums draw apart"
        );
        let totals = super::find_body::<TotalsBody<Shelf>>(&rig.phases).expect("a totals row");
        Self {
            rig,
            totals,
            sums,
            frame: 0,
        }
    }

    /// The other filter's publication applied, then the frame. Returns the
    /// frame's Paint visits.
    ///
    /// # Panics
    ///
    /// If the frame built, or did not repaint the totals row.
    #[inline]
    pub fn step(&mut self) -> u64 {
        self.frame = self.frame.wrapping_add(1);
        self.rig.apply_kept();
        let v = self.rig.frame();
        assert_eq!(v.lane(BUILD), 0, "a filter's apply builds nothing");
        let totals = self.totals.index();
        assert!(
            self.rig
                .delta
                .segments()
                .iter()
                .any(|w| w.id.index() == totals),
            "a filter's apply repaints the totals row"
        );
        v.lane(PAINT)
    }

    /// Assert the sums are the filter's the last step applied, and every
    /// row in view shows its key's newest row. Not timed.
    ///
    /// # Panics
    ///
    /// If the sums are another filter's, or a row shows the blank or
    /// another key's row.
    pub fn assert_shown(&mut self) {
        let want = self.sums[usize::from(self.frame.is_multiple_of(2))];
        assert_eq!(self.rig.sideways_and_totals().1, want, "the filter's sums");
        self.rig.assert_shown(SCENE_ROWS, "a filter's apply");
    }
}

/// How a [`DragLoad`] drags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Drag {
    /// `table/thumb_drag_100k_30x20`: seeded random fractions, 20 columns.
    Random,
    /// `table/thumb_drag_cold_100k` and `_1m`: down through rows never shown,
    /// `COLD_STEP` rows a frame, 20 columns.
    Cold,
    /// `table/thumb_drag_text_100k`: [`Self::Random`] with 2 `Ref` text
    /// columns of 100,000 names.
    Text,
}

/// A thumb drag over a fed table: 30 rows in view (see the module doc).
pub struct DragLoad {
    rig: Rig,
    drag: Drag,
    rng: Rng,
    /// The top rows a cold drag can reach.
    span: u32,
    frame: u32,
}

impl DragLoad {
    /// Mount the 30-row scene over `count` rows for `drag`, and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or `count` is
    /// not past the pool.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>, count: u32, drag: Drag) -> Self {
        assert!(
            count > u32::from(SCENE_POOL) * 4,
            "a drag runs past the pool"
        );
        let cols = if drag == Drag::Text {
            Cols::Text
        } else {
            Cols::Twenty
        };
        let rig = Rig::new(theme, fonts, count, SCENE_POOL, cols, (1_600, SCENE_H));
        Self {
            rig,
            drag,
            rng: Rng::new(0x6472_6167),
            span: count - SCENE_ROWS,
            // A cold drag's first step moves too: frame 0 is where it is.
            frame: 1,
        }
    }

    /// One thumb move, then the frame. Returns the frame's Paint visits.
    ///
    /// # Panics
    ///
    /// If the frame built or measured, or painted past every slot and Rows,
    /// or the realized rows do not cover the viewport.
    #[inline]
    pub fn step(&mut self) -> u64 {
        let f = match self.drag {
            Drag::Random | Drag::Text => {
                #[expect(clippy::cast_precision_loss, reason = "below 2^20")]
                let f = self.rng.below(1 << 20) as f64 / f64::from(1_u32 << 20);
                f
            }
            Drag::Cold => {
                // Past the rows in view each frame: every row shown is new.
                let top = (u64::from(self.frame) * u64::from(COLD_STEP)) % u64::from(self.span);
                #[expect(clippy::cast_precision_loss, reason = "below 2^24")]
                let f = top as f64 / f64::from(self.span);
                f
            }
        };
        self.frame = self.frame.wrapping_add(1);
        self.step_to(f)
    }

    /// The thumb moved to the fraction `f` of the range, then the frame.
    /// Returns the frame's Paint visits.
    ///
    /// # Panics
    ///
    /// As [`Self::step`].
    #[inline]
    pub fn step_to(&mut self, f: f64) -> u64 {
        self.rig.set_fraction(f);
        let v = self.rig.frame();
        self.rig.assert_moved(v, "a thumb drag");
        assert!(self.rig.covers(SCENE_ROWS), "a thumb drag shows every row");
        v.lane(PAINT)
    }

    /// Assert every row in view shows its key's newest row. Not timed.
    ///
    /// # Panics
    ///
    /// If one shows the blank or another key's row.
    pub fn assert_shown(&mut self) {
        self.rig.assert_shown(SCENE_ROWS, "a thumb drag");
    }

    /// The steps that changed Rows' height and not its selection and hover
    /// nodes' box. Not timed.
    #[must_use]
    pub const fn height_only_moves(&self) -> u32 {
        self.rig.height_only
    }
}

/// A fling over 100,000 rows in 8 columns, 30 rows in view.
pub struct FlingLoad {
    rig: Rig,
    /// Points a frame, signed.
    speed: f32,
}

/// The fling's start: 20,000 pt/s at 165 Hz.
const FLING_START: f32 = 20_000.0 / 165.0;
/// Its decay a frame.
const FLING_DECAY: f32 = 0.985;

impl FlingLoad {
    /// Mount the 8-column scene over 100,000 rows at row 1,000, and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or row 1,000
    /// is not reached.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let mut rig = Rig::new(
            theme,
            fonts,
            100_000,
            SCENE_POOL,
            Cols::Eight,
            (960, SCENE_H),
        );
        rig.scroll_to(1_000);
        Self {
            rig,
            speed: FLING_START,
        }
    }

    /// One fling frame. Returns the frame's Paint visits.
    ///
    /// # Panics
    ///
    /// If the frame built or measured, or painted past every slot and Rows,
    /// or the realized rows do not cover the viewport.
    #[inline]
    pub fn step(&mut self) -> u64 {
        if self.speed.abs() < 0.5 {
            self.speed = FLING_START.copysign(-self.speed);
        }
        let top = self.rig.top();
        if (top < 100 && self.speed < 0.0) || (top > 99_800 && self.speed > 0.0) {
            self.speed = -self.speed;
        }
        self.rig.scroll_by(self.speed);
        self.speed *= FLING_DECAY;
        let v = self.rig.frame();
        self.rig.assert_moved(v, "a fling frame");
        assert!(self.rig.covers(SCENE_ROWS), "a fling frame shows every row");
        v.lane(PAINT)
    }

    /// Assert every row in view shows its key's newest row. Not timed.
    ///
    /// # Panics
    ///
    /// If one shows the blank or another key's row.
    pub fn assert_shown(&mut self) {
        self.rig.assert_shown(SCENE_ROWS, "a fling frame");
    }
}

/// 5 sorted-value ticks a frame on 100,000 rows in 8 columns, sorted by
/// that value, scrolled to the middle with the cursor in view.
pub struct TicksLoad {
    rig: Rig,
    /// Whether the source keeps the cursor's row in a cell of its own.
    cell: bool,
    /// The ticking keys and their two rows, written by turns.
    ticks: Vec<(u32, [Row; 2])>,
    top: u32,
    cursor: u32,
    frame: u32,
}

impl TicksLoad {
    /// Mount, sort by value, scroll to row 50,000, select the row 5 below
    /// it, and make the two publications the steps apply.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the setup
    /// does not land where it goes.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::mount(theme, fonts, Mode::Plain, false)
    }

    /// [`Self::new`] on a source that keeps the cursor's row in a cell of
    /// its own ([`FedSource::with_cursor_cell`]): the same ticks and the
    /// same cursor, so its difference from [`Self::new`]'s is that cell's
    /// standing cost. Each row a step drains is compared with the cursor's
    /// slot; none is the cursor's, so nothing is copied.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    #[must_use]
    pub fn with_cursor_cell(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::mount(theme, fonts, Mode::Cursor, false)
    }

    /// [`Self::with_cursor_cell`] with the cursor on a ticking row in view
    /// (row 50,002): each frame its row moves out of view or back, so the
    /// cursor's slot changes, and its write and the move each copy it into
    /// its cell. A selected row in a live, re-sorting table.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    #[must_use]
    pub fn with_cursor_ticking(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::mount(theme, fonts, Mode::Cursor, true)
    }

    fn mount(theme: &Theme, fonts: Arc<FontLibrary>, mode: Mode, ticking: bool) -> Self {
        let mut rig = Rig::mount(
            theme,
            fonts,
            100_000,
            SCENE_POOL,
            Cols::Eight,
            (960, SCENE_H),
            mode,
        );
        rig.control.sort_by(SortSpec::asc(VALUE));
        rig.publish();
        rig.scroll_to(50_000);
        let cursor = rig.key_at(if ticking { 50_002 } else { 50_005 });
        rig.select(cursor);
        // 2 keys in view, 3 far from it; each moves by about 150 rows.
        let mut ticks = Vec::with_capacity(5);
        for p in [50_002, 50_020, 10, 30_000, 90_000] {
            let key = rig.key_at(p);
            assert!(
                ticking || key != cursor,
                "the cursor's row ticks only when asked"
            );
            let row = rig.row_of(key);
            let moved = Row {
                value: row.value + 1_500,
                ..row
            };
            ticks.push((key, [row, moved]));
        }
        for &(key, [_, moved]) in &ticks {
            rig.tx.upsert(key, moved).expect("a live key");
        }
        rig.publish_keeping();
        let top = rig.top();
        Self {
            rig,
            cell: mode == Mode::Cursor,
            ticks,
            top,
            cursor,
            frame: 0,
        }
    }

    /// One frame of 5 ticks and their publication. Returns the frame's
    /// Paint visits.
    ///
    /// # Panics
    ///
    /// If the frame built or measured, or painted past every slot and Rows,
    /// or the position or the cursor's key moved.
    #[inline]
    pub fn step(&mut self) -> u64 {
        // Even frames write the first rows and apply the order kept for
        // them; odd frames the moved rows and theirs.
        let turn = usize::from(!self.frame.is_multiple_of(2));
        self.frame = self.frame.wrapping_add(1);
        for &(key, rows) in &self.ticks {
            let _ = self.rig.tx.upsert(key, rows[turn]);
        }
        self.rig.apply_kept();
        let v = self.rig.frame();
        self.rig.assert_moved(v, "a tick frame");
        assert_eq!(self.rig.top(), self.top, "ticks keep the position");
        assert_eq!(self.rig.cursor(), Some(self.cursor), "and the cursor's key");
        v.lane(PAINT)
    }

    /// Assert every row in view shows its key's newest row, the ticked
    /// ones' included. Not timed.
    ///
    /// # Panics
    ///
    /// If one shows the blank or another key's row.
    pub fn assert_shown(&mut self) {
        self.rig.assert_shown(SCENE_ROWS, "a tick frame");
        if self.cell {
            assert!(
                self.rig.fed.cursor_cell().is_some(),
                "the source keeps the cursor's cell"
            );
            // The row the last step wrote for a ticking cursor: the moved
            // one before the first step (the setup's), then by turns.
            let want = match self.ticks.iter().find(|&&(key, _)| key == self.cursor) {
                Some(&(_, rows)) => {
                    let last = self.frame.wrapping_sub(1);
                    let turn = if self.frame == 0 {
                        1
                    } else {
                        usize::from(!last.is_multiple_of(2))
                    };
                    rows[turn]
                }
                None => self.rig.row_of(self.cursor),
            };
            let lease = self.rig.phases.lease();
            let cells = &lease.state(self.rig.state).expect("shelf").cells;
            assert_eq!(
                *cells[usize::from(SCENE_POOL)].get(&lease),
                want,
                "the cursor's cell holds the cursor's row"
            );
        }
    }
}

/// The apply of a full re-sort of 100,000 rows in 8 columns, scrolled to
/// the middle with the cursor in view.
pub struct ResortLoad {
    rig: Rig,
    top: u32,
    cursor: u32,
}

impl ResortLoad {
    /// Mount, sort by value up, scroll to row 50,000, select the row 5
    /// below it, and make the descending order the steps apply by turns.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the setup
    /// does not land where it goes.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let mut rig = Rig::new(
            theme,
            fonts,
            100_000,
            SCENE_POOL,
            Cols::Eight,
            (960, SCENE_H),
        );
        rig.control.sort_by(SortSpec::asc(VALUE));
        rig.publish();
        rig.scroll_to(50_000);
        let cursor = rig.key_at(50_005);
        rig.select(cursor);
        rig.control.sort_by(SortSpec::desc(VALUE));
        rig.publish_keeping();
        let top = rig.top();
        Self { rig, top, cursor }
    }

    /// One re-sort's apply, then the frame. Returns the frame's Paint
    /// visits.
    ///
    /// # Panics
    ///
    /// If the frame built or measured, or painted past every slot and Rows,
    /// or the position or the cursor's key moved.
    #[inline]
    pub fn step(&mut self) -> u64 {
        self.rig.apply_kept();
        let v = self.rig.frame();
        self.rig.assert_moved(v, "a re-sort");
        assert_eq!(self.rig.top(), self.top, "a re-sort keeps the position");
        assert_eq!(self.rig.cursor(), Some(self.cursor), "and the cursor's key");
        v.lane(PAINT)
    }

    /// Assert every row in view shows its key's newest row in the order
    /// applied. Not timed.
    ///
    /// # Panics
    ///
    /// If one shows the blank or another key's row.
    pub fn assert_shown(&mut self) {
        self.rig.assert_shown(SCENE_ROWS, "a re-sort");
    }
}

/// A scroll inside the realized window of a fed table over 1,000,000 rows:
/// 24 slots, 10 rows in view, at its middle.
pub struct FedScrollLoad {
    rig: Rig,
    frame: u32,
}

impl FedScrollLoad {
    /// Mount over 1,000,000 rows, scroll to the middle row and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the middle
    /// row is not reached.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let mut rig = Rig::new(
            theme,
            fonts,
            1_000_000,
            SMALL_POOL,
            Cols::Eight,
            (960, SMALL_H),
        );
        rig.scroll_to(500_000);
        Self { rig, frame: 0 }
    }

    /// One scroll of 1 point, then the frame. Returns the frame's Props
    /// visits (2).
    ///
    /// # Panics
    ///
    /// If the frame ran any Build, Measure, Place or Paint visit, or did not
    /// write exactly the port's and its bar's rows.
    #[inline]
    pub fn step(&mut self) -> u64 {
        let dy = if self.frame.is_multiple_of(2) {
            1.0
        } else {
            -1.0
        };
        self.frame = self.frame.wrapping_add(1);
        self.rig.scroll_by(dy);
        let v = self.rig.frame();
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
            [0; 4],
            "a scroll inside the window runs no Build, Measure, Place or Paint"
        );
        assert_eq!(v.lane(PROPS), 2, "the port's Props and the bar's");
        assert_eq!(
            self.rig.delta.rows().len(),
            2,
            "the port's row and the bar's written"
        );
        v.lane(PROPS)
    }

    /// Assert every row in view shows its key's newest row. Not timed.
    ///
    /// # Panics
    ///
    /// If one shows the blank or another key's row.
    pub fn assert_shown(&mut self) {
        self.rig.assert_shown(SMALL_ROWS, "a scroll in the window");
    }
}

/// The row [`FedArrowLoad`] scrolls to, and the first and last rows its
/// cursor walks: 2 rows inside the 10 in view, so the 2-row reveal never
/// scrolls.
const ARROW_TOP: u32 = 50_000;
const ARROW_WALK: (u32, u32) = (ARROW_TOP + 2, ARROW_TOP + SMALL_ROWS - 3);

/// An arrow key on a fed table over 100,000 rows: 24 slots, 10 rows in
/// view, at its middle (see the module doc).
///
/// The cursor never leaves the window, so no row is watched: each step
/// times the selection's follow with no watch to move, and a watch that
/// moves is not timed.
pub struct FedArrowLoad {
    rig: Rig,
    /// The selection node: the one node each step repaints.
    selection: NodeId,
    /// The cursor's position, and whether it walks down.
    pos: u32,
    down: bool,
}

impl FedArrowLoad {
    /// Mount over 100,000 rows, scroll to row 50,000, select the row at
    /// the walk's start and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land within its waits, or row 50,000
    /// is not reached.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let mut rig = Rig::new(
            theme,
            fonts,
            100_000,
            SMALL_POOL,
            Cols::Eight,
            (960, SMALL_H),
        );
        rig.scroll_to(ARROW_TOP);
        let key = rig.key_at(ARROW_WALK.0);
        rig.select(key);
        assert_eq!(rig.top(), ARROW_TOP, "the walk's first row needs no reveal");
        let selection = super::find_body::<crate::table::SelectionBody<Shelf>>(&rig.phases)
            .expect("the table mounts its selection node");
        Self {
            rig,
            selection,
            pos: ARROW_WALK.0,
            down: true,
        }
    }

    /// One arrow (down, or up at the walk's end), then the frame. Returns
    /// the frame's Paint visits (1).
    ///
    /// # Panics
    ///
    /// If the frame ran any Build, Measure, Place or Props visit, or did
    /// not repaint exactly the selection node into one segment.
    #[inline]
    pub fn step(&mut self) -> u64 {
        if self.pos >= ARROW_WALK.1 {
            self.down = false;
        } else if self.pos <= ARROW_WALK.0 {
            self.down = true;
        }
        let verb = if self.down { Nav::Down } else { Nav::Up };
        self.pos = if self.down {
            self.pos + 1
        } else {
            self.pos - 1
        };
        self.rig.nav(verb);
        let v = self.rig.frame();
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PROPS)],
            [0; 4],
            "an arrow inside the reveal's margin runs no Build, Measure, Place or Props"
        );
        assert_eq!(
            v.lane(PAINT),
            1,
            "an arrow repaints only the selection node"
        );
        let segments = self.rig.delta.segments();
        assert!(
            segments.len() == 1 && segments[0].id.index() == self.selection.index(),
            "an arrow emits only the selection node's segment"
        );
        v.lane(PAINT)
    }

    /// Assert the cursor is on the walk's row, which shows its key's
    /// newest row, as does every row in view. Not timed.
    ///
    /// # Panics
    ///
    /// If the cursor is elsewhere, or a row shows the blank or another
    /// key's row.
    pub fn assert_shown(&mut self) {
        let key = self.rig.key_at(self.pos);
        assert_eq!(
            self.rig.cursor(),
            Some(key),
            "the cursor is on row {}",
            self.pos
        );
        assert_eq!(self.rig.top(), ARROW_TOP, "nothing scrolled");
        self.rig.assert_shown(SMALL_ROWS, "an arrow");
    }
}

/// A column resize drag on a fed table, 30 rows in view in the middle of
/// its rows.
///
/// The first column's right edge held, each frame moves it a point: out
/// over 16 points and back ([`Self::new`], [`Self::rows`]), or in only,
/// over a column of names ([`Self::text`]).
pub struct FedResizeLoad {
    rig: Rig,
    /// The edge where the press began.
    edge: f32,
    /// The column's width the drag starts from: its own, rounded up to a
    /// whole point.
    start: f32,
    frame: u32,
    /// In only, a new width every frame, for at most this many frames (to
    /// the head's least).
    fresh: Option<u32>,
}

impl FedResizeLoad {
    /// The drag over 100,000 rows in 8 columns of figures,
    /// `table/resize_drag_100k`.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), the head is
    /// not mounted, or the press does not take the edge.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::rows(theme, fonts, 100_000)
    }

    /// The drag over `count` rows in 8 columns of figures: the frame's
    /// work does not grow with the rows (test 33's instructions).
    ///
    /// # Panics
    ///
    /// As [`Self::new`], or if `count` is under 1,000.
    #[must_use]
    pub fn rows(theme: &Theme, fonts: Arc<FontLibrary>, count: u32) -> Self {
        assert!(
            count >= 1_000,
            "the scene scrolls to the middle of its rows"
        );
        Self::mount(theme, fonts, count, Cols::Eight, 960, false)
    }

    /// The drag over 100,000 rows, the first of 20 columns a column of
    /// names, in a point a frame until the head's least,
    /// `table/resize_drag_text_100k`: every frame's width is new and
    /// narrower, so the names in view are cut anew and each cut is shaped.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    #[must_use]
    pub fn text(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::mount(theme, fonts, 100_000, Cols::Text, 1_920, true)
    }

    fn mount(
        theme: &Theme,
        fonts: Arc<FontLibrary>,
        count: u32,
        cols: Cols,
        width: u32,
        fresh: bool,
    ) -> Self {
        let mut rig = Rig::mount(
            theme,
            fonts,
            count,
            SCENE_POOL,
            cols,
            (width, SCENE_H),
            Mode::Resizable,
        );
        rig.scroll_to(count / 2);
        let [x0, edge] = rig.head_box(0);
        let start = (edge - x0).ceil();
        // In only: a frame a point, while the width stays over the least.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a whole width of a few hundred points"
        )]
        let fresh = fresh.then(|| (start - MIN_COL_W).max(1.0) as u32 - 1);
        let at = Point::new(edge, 0.5 * ROW_H);
        let stamp = Stamp::at(Instant::now());
        rig.send(Input::Move { at, stamp });
        rig.send(Input::Down {
            button: Button::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        });
        let _ = rig.frame();
        Self {
            rig,
            edge,
            start,
            frame: 0,
            fresh,
        }
    }

    /// How far the edge is from where the press began after `frame`
    /// frames: 1, 2, .. 16, 15, .. 1, 2, .., or in by `frame` + 1.
    #[expect(clippy::cast_precision_loss, reason = "a few hundred at most")]
    fn dx(&self, frame: u32) -> f32 {
        if self.fresh.is_some() {
            return -((frame + 1) as f32);
        }
        let turn = frame % 30;
        (if turn < 16 { turn + 1 } else { 31 - turn }) as f32
    }

    /// The edge moves a point, then the frame. Returns the frame's Paint
    /// visits.
    ///
    /// # Panics
    ///
    /// If the frame built, or measured or painted past the head and every
    /// slot and the nodes between them, or an out-only drag ran past its
    /// frames.
    #[inline]
    pub fn step(&mut self) -> u64 {
        // A width other than the last frame's every frame; one never seen
        // before on an in-only drag.
        if let Some(most) = self.fresh {
            assert!(self.frame < most, "the drag ran past its room");
        }
        let dx = self.dx(self.frame);
        self.frame = self.frame.wrapping_add(1);
        let at = Point::new(self.edge + dx, 0.5 * ROW_H);
        self.rig.send(Input::Move {
            at,
            stamp: Stamp::at(Instant::now()),
        });
        let v = self.rig.frame();
        // The head, the table (its tiers), Rows, the selection and hover
        // nodes, and the slots: the window, never the rows.
        let window = u64::from(self.rig.pool) + 6;
        assert_eq!(v.lane(BUILD), 0, "a resize frame builds nothing");
        assert!(
            v.lane(MEASURE) <= window && v.lane(PAINT) <= window,
            "a resize frame lays out and paints the window: {} Measures, {} Paints",
            v.lane(MEASURE),
            v.lane(PAINT)
        );
        assert!(
            v.lane(PAINT) >= u64::from(SCENE_ROWS),
            "a resize frame paints every row in view: {} Paints",
            v.lane(PAINT)
        );
        v.lane(PAINT)
    }

    /// Assert every row in view shows its key's newest row, and the head
    /// laid the first column out where the edge is. Not timed.
    ///
    /// # Panics
    ///
    /// If one shows the blank or another key's row, or the column is not
    /// as wide as the drag.
    pub fn assert_shown(&mut self) {
        self.rig.assert_shown(SCENE_ROWS, "a resize drag");
        let dx = self.dx(self.frame.wrapping_sub(1));
        let [x0, x1] = self.rig.head_box(0);
        let want = self.start + dx;
        assert!(
            (x1 - x0 - want).abs() < 1e-3,
            "the column follows the drag: {} wide, {want} wanted",
            x1 - x0
        );
    }
}

/// The rows [`FedSelectLoad`] scrolls to: the last 10 in view.
const SELECT_TOP: u32 = 100_000 - SMALL_ROWS;

/// A Shift-click on a multi-select fed table over 100,000 rows, 24 slots,
/// 10 rows in view at the end of its rows, the anchor on the first row.
///
/// Each step clicks one of the last two rows with Shift held, the other
/// than the step before: the set becomes every row from the first to it,
/// 99,999 or 100,000 keys.
pub struct FedSelectLoad {
    rig: Rig,
    /// Whether the last step clicked the last row.
    last: bool,
    /// The nodes a step repaints: Rows (its fills), the selection node
    /// (the cursor's row) and the hover node (the row pressed).
    painted: [NodeId; 3],
}

impl FedSelectLoad {
    /// Mount over 100,000 rows, click the first row (the anchor), and
    /// scroll to the last 10.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land within its waits, the click
    /// does not select the first row, or the last rows are not reached.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let rig = Rig::mount(
            theme,
            fonts,
            100_000,
            SMALL_POOL,
            Cols::Eight,
            (960, SMALL_H),
            Mode::Multi,
        );
        let painted = [
            super::find_body::<crate::table::RowsBody<Shelf, Row>>(&rig.phases),
            super::find_body::<crate::table::SelectionBody<Shelf>>(&rig.phases),
            super::find_body::<crate::table::HoverBody<Shelf, Row>>(&rig.phases),
        ]
        .map(|node| node.expect("the table mounts Rows and its selection and hover nodes"));
        let mut load = Self {
            rig,
            last: true,
            painted,
        };
        load.click(0, Modifiers::NONE);
        let first = load.rig.key_at(0);
        assert_eq!(load.rig.cursor(), Some(first), "the click selects row 0");
        load.rig.scroll_to(SELECT_TOP);
        load
    }

    /// A click with `modifiers` held on the row `v` rows under the top
    /// one, then the frame.
    fn click(&mut self, v: u32, modifiers: Modifiers) -> Visits {
        #[expect(clippy::cast_precision_loss, reason = "a row in view")]
        let at = Point::new(100.0, ROW_H * (1.5 + v as f32));
        let stamp = Stamp::at(Instant::now());
        self.rig.send(Input::Move { at, stamp });
        self.rig.send(Input::Down {
            button: Button::Primary,
            at,
            modifiers,
            stamp,
        });
        self.rig.send(Input::Up {
            button: Button::Primary,
            at,
            modifiers,
            stamp,
        });
        self.rig.frame()
    }

    /// One Shift-click on the last row or the one above it, the other than
    /// the last step's, then the frame. Returns the frame's Paint visits.
    ///
    /// # Panics
    ///
    /// If the frame ran any Build, Measure, Place or Props visit, or
    /// painted any node but Rows and the selection and hover nodes (a
    /// slot's look).
    #[inline]
    pub fn step(&mut self) -> u64 {
        self.last = !self.last;
        let v = self.click(SMALL_ROWS - 2 + u32::from(self.last), Modifiers::SHIFT);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PROPS)],
            [0; 4],
            "a Shift-click runs no Build, Measure, Place or Props"
        );
        assert!(
            self.rig
                .delta
                .segments()
                .iter()
                .all(|w| self.painted.iter().any(|n| n.index() == w.id.index())),
            "a Shift-click repaints Rows and the selection and hover nodes, \
             never a slot"
        );
        v.lane(PAINT)
    }

    /// Assert the set is every row from the first to the cursor's, and the
    /// cursor on the row the last step clicked. Not timed.
    ///
    /// # Panics
    ///
    /// If the cursor or the set is elsewhere.
    pub fn assert_shown(&mut self) {
        let p = SELECT_TOP + SMALL_ROWS - 2 + u32::from(self.last);
        let key = self.rig.key_at(p);
        assert_eq!(self.rig.cursor(), Some(key), "the cursor is on row {p}");
        let lease = self.rig.phases.lease();
        let table = &lease.state(self.rig.state).expect("shelf").table;
        assert_eq!(
            table.selected_count(&lease),
            p + 1,
            "rows 0 to {p} selected"
        );
        assert!(
            table.is_selected(&lease, key),
            "the cursor's row is selected"
        );
        self.rig.assert_shown(SMALL_ROWS, "a Shift-click");
    }
}
