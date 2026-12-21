//! The table's tick and arrow: the timing check's `table/` frames
//! (kui-render-bench's `ab`) and the perfcheck rows `table/tick_256x50*` and
//! `table/arrow`, one definition for both. Not API.
//!
//! [`TickLoad`] mounts a 50-slot table over 256 keyed 128-byte product rows
//! in 8 fixed numeric columns, built as its [`Arm`] says. Each
//! [`TickLoad::step`] applies 256 `Local::edit_if` writes that each change
//! their row, then runs the frame: Paint re-runs on exactly the 50 shown
//! slots and nothing else runs. Each step asserts that (0 Build, Measure,
//! Place and Props visits, 50 Paint visits, 50 segments written, at least
//! `MIN_GLYPHS` glyphs drawn, exactly the arm's quads), so a step that did
//! less stops the run instead of reading as faster. Each step adds one to
//! every row's `units`, kept within four digits (1,000 to 9,999), so a long
//! run draws the same glyph counts as a short one.
//!
//! [`ArrowLoad`] mounts a 64-slot table over keys 0 to 63, 10 rows shown.
//! Each [`ArrowLoad::step`] selects the next key from code, as an arrow key
//! does, walking keys 12 to 38 and back, so the 2-row reveal scrolls by one
//! row at each end and the offset never reaches 0 (the head stays still).
//! Each step asserts 0 Build, Measure and Place visits, the port's and its
//! bar's Props exactly on the steps whose reveal scrolls (the walk's top row
//! is computed apart), and one Paint and one segment, the selection node's
//! (a slot reads no look), so a step that did less stops the run.
//!
//! [`ScrollLoad`], [`ShiftLoad`] and [`StepLoad`] mount a 24-slot table
//! past its pool (design 1.5 §6.1): a scroll of a point inside the realized
//! window, which writes only the port's and its bar's rows; a publication
//! that shifts every position by one, which repaints at most 2 slots, at
//! the top or scrolled down (anchored: the top row keeps its screen row);
//! and a scroll of one window step, which re-keys at most 2 slots.
//!
//! The fed table's frames (`fed`: [`DragLoad`], [`FlingLoad`],
//! [`TicksLoad`], [`ResortLoad`], [`FedScrollLoad`], [`FedArrowLoad`] and
//! [`FedResizeLoad`]) mount a table whose rows a data worker orders, for
//! design 1.5 §6.1's fed-table rows, the fed table's arrow and its column
//! resize (over figures, and over names at a new width every frame).
//! [`PinnedScrollLoad`], [`PinnedDragLoad`] and [`CrossingLoad`] run a fed
//! table that pins its first column, split, and [`TotalsFilterLoad`] one
//! with a totals row.
//!
//! The caller brings the theme and the fonts, so the table reaches no theme
//! crate and no test font of its own (kui-core's dependency gate).

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::layout::Align;
use kui_core::node::NodeId;
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    BUILD, Config, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::time::FrameInstant;
use kui_records::{DeltaCapacity, FrameDelta, KindId};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{Component, Theme, Ui};

use crate::{Cell, Col, Level, RowAction, RowInk, RowKey, Slot, Source, Table, TableState, Tone};

mod fed;
pub use fed::{
    CrossingLoad, Drag, DragLoad, FedArrowLoad, FedResizeLoad, FedScrollLoad, FedSelectLoad,
    FlingLoad, PinnedDragLoad, PinnedScrollLoad, ResortLoad, TicksLoad, TotalsFilterLoad,
};

/// The keys the table names.
const TOTAL_KEYS: usize = 256;
/// The slots it mounts, each shown.
const VISIBLE_SLOTS: u16 = 50;
/// A row's height in logical points.
const ROW_H: f32 = 20.0;
/// The fewest glyphs a tick's frame draws: the digits, signs, points and
/// percent marks of its 50 slots' 400 figures, read from a run (2,154 and
/// 2,155 by turns, repeating every four ticks). A slot that drew fewer
/// cells, an overflow mark or dashes in place of figures draws fewer.
const MIN_GLYPHS: u32 = 2_154;
/// The glyphs each slot's row-action labels add in [`Arm::Actions`]
/// ("EDIT", "UP", "DN").
const ACTION_GLYPHS: u32 = 8;
/// The quads a tick's frame draws in [`Arm::Alerts`]: one alert fill on
/// each of the 10 alerting shown rows (keys 0, 25, ..., 225). The other
/// arms draw none (live rows read no recipe; no key draws its recipe).
const ALERT_QUADS: u32 = 10;

/// How the tick's table is built: one perfcheck row and one timing-check
/// workload each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arm {
    /// `table/tick_256x50`: no row actions, no alerts.
    Plain,
    /// `table/tick_256x50_actions`: three row actions (a key, then a group
    /// of two), whose labels each slot draws flat in its row ink; no key
    /// draws its recipe (no row is hovered).
    Actions,
    /// `table/tick_256x50_alerts`: built with `.alerts(true)`, one in five
    /// shown rows alerting until an hour out, so each frame 10 slots draw
    /// the alert fill and ask to paint again at its end. The plain row is
    /// the arm with alerts off. It runs at 50 slots, as the other arms do,
    /// not the contract's 64; a wheel with alerts on has no arm yet (read
    /// in W6a's measurement).
    Alerts,
}

/// Three row actions with neutral labels.
static ACTIONS: [RowAction; 3] = [
    RowAction::new(0, "EDIT").width(40.0),
    RowAction::new(1, "UP").width(28.0).group(0),
    RowAction::new(2, "DN").width(28.0).group(0),
];

/// A 128-byte product row.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProductRow {
    low: i64,
    high: i64,
    mid: i64,
    change: i64,
    units: u64,
    on_hand: u64,
    rate_bps: i64,
    ratio_bps: i64,
    generation: u32,
    sign: i8,
    /// Alerts in [`Arm::Alerts`] (one key in 25: one shown row in five).
    alerting: bool,
    _pad: [u8; 58],
}

const _: () = assert!(size_of::<ProductRow>() == 128);

impl ProductRow {
    const fn new(seed: i64) -> Self {
        Self {
            low: 10_000 + seed * 5,
            high: 10_010 + seed * 5,
            mid: 10_005 + seed * 5,
            change: (seed % 40) - 20,
            units: 1_000 + seed.unsigned_abs() * 17,
            on_hand: 5_000 + seed.unsigned_abs() * 31,
            rate_bps: 2_450 + (seed % 300),
            ratio_bps: 5_000 - (seed % 400) * 5,
            generation: 1,
            sign: if seed % 2 == 0 { 1 } else { -1 },
            alerting: seed % 25 == 0,
            _pad: [0; 58],
        }
    }
}

kui_core::state! {
    struct ShelfState {
        table: TableState,
        rows: Box<[Local<ProductRow>]>,
        link_live: Local<bool>,
        /// When an alerting row's alert ends: an hour after the mount.
        alert_until: Local<FrameInstant>,
    }
}

static COLS: [Col; 8] = [
    Col {
        id: 0,
        title: "LOW",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 1,
        title: "TOP",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 2,
        title: "MEAN",
        chars: 8,
        align: Align::Max,
        priority: 1,
    },
    Col {
        id: 3,
        title: "CHG",
        chars: 7,
        align: Align::Max,
        priority: 1,
    },
    Col {
        id: 4,
        title: "NUM",
        chars: 7,
        align: Align::Max,
        priority: 2,
    },
    Col {
        id: 5,
        title: "OH",
        chars: 7,
        align: Align::Max,
        priority: 2,
    },
    Col {
        id: 6,
        title: "RT",
        chars: 7,
        align: Align::Max,
        priority: 3,
    },
    Col {
        id: 7,
        title: "RATIO",
        chars: 7,
        align: Align::Max,
        priority: 3,
    },
];

#[inline(never)]
fn row_at(state: &ShelfState, key: RowKey) -> &Local<ProductRow> {
    let idx = (key as usize).min(state.rows.len() - 1);
    &state.rows[idx]
}

#[inline(never)]
fn cell_fn(row: &ProductRow, col: u8) -> Cell {
    let chg_tone = if row.sign >= 0 {
        Tone::Positive
    } else {
        Tone::Negative
    };
    match col {
        0 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        1 => Cell::Num(Num::scaled(Fixed::new(row.high, 2)), Tone::Plain),
        2 => Cell::Num(Num::scaled(Fixed::new(row.mid, 2)), Tone::Muted),
        3 => Cell::Num(Num::scaled(Fixed::new(row.change, 2)).with_sign(), chg_tone),
        4 => Cell::Num(Num::uint(row.units), Tone::Plain),
        5 => Cell::Num(Num::uint(row.on_hand), Tone::Plain),
        6 => Cell::Num(
            Num::scaled(Fixed::new(row.rate_bps, 2)).with_percent(),
            Tone::Plain,
        ),
        7 => Cell::Num(Num::scaled(Fixed::new(row.ratio_bps, 4)), Tone::Plain),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn ink_fn(rd: &Rd<'_, lane::Paint>, state: &ShelfState, _row: &ProductRow) -> RowInk {
    let level = if *rd.local(&state.link_live) {
        Level::Live
    } else {
        Level::Stale
    };
    RowInk {
        level,
        alert_until: None,
    }
}

/// [`ink_fn`], with an alert on the rows that alert ([`Arm::Alerts`]).
#[inline(never)]
fn ink_alerts(rd: &Rd<'_, lane::Paint>, state: &ShelfState, row: &ProductRow) -> RowInk {
    let mut ink = ink_fn(rd, state, row);
    if row.alerting {
        ink.alert_until = Some(*rd.local(&state.alert_until));
    }
    ink
}

#[derive(PartialEq)]
struct TickScreen {
    source: Source<ShelfState, ProductRow>,
    figures: StyleId,
    text: StyleId,
    arm: Arm,
}

impl Component for TickScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let table = match self.arm {
            Arm::Plain => Table::new(&COLS, self.source, cell_fn, ink_fn),
            Arm::Actions => Table::new(&COLS, self.source, cell_fn, ink_fn).row_actions(&ACTIONS),
            Arm::Alerts => Table::new(&COLS, self.source, cell_fn, ink_alerts).alerts(true),
        };
        ui.add(table.styles(self.figures, self.text));
    }
}

/// Mount a `slot_count`-slot table over the 256 rows, built for `arm`,
/// under `theme` with `fonts` in a `viewport`, showing `slots`; run its first
/// frame and wait for its figures' numeric table to land, so no
/// step measures that wait.
fn mount(
    theme: &Theme,
    fonts: Arc<FontLibrary>,
    arm: Arm,
    slot_count: u16,
    slots: impl IntoIterator<Item = Slot>,
    viewport: (u32, u32),
) -> (Phases, FrameDelta, StateId<ShelfState>) {
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(&base.numeric().single_line());
    let text = declared.declare(&base.single_line());

    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(fonts, declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(viewport.0, viewport.1, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let st = lease.insert_state(|cx| ShelfState {
            table: TableState::new(cx, slot_count, ROW_H),
            rows: (0..TOTAL_KEYS as i64)
                .map(|i| cx.local(ProductRow::new(i)))
                .collect(),
            link_live: cx.local(true),
            alert_until: cx.local(FrameInstant::from_input(
                Instant::now() + Duration::from_hours(1),
            )),
        });
        lease.update(st, |s: &mut ShelfState, marks: &mut Marks| {
            s.table.set_rows(marks, slots);
        });
        (themes, st)
    };

    let source = Source::keyed(ShelfState::table(state), row_at);
    let mut phases = unrooted.root(themes.root(TickScreen {
        source,
        figures,
        text,
        arm,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);

    // Wait for `figures`' numeric table to land before any step.
    wait_for_numeric(&mut phases, figures);
    // Settle the waiter's repaint once the numeric table has landed.
    delta.reset();
    phases.frame(false, &mut delta);
    (phases, delta, state)
}

/// The waits of 1 ms [`wait_for_numeric`] counts before it gives up: at
/// least a minute of waiting while the process runs.
const NUMERIC_WAITS: u32 = 60_000;

/// Wait for `figures`' numeric table, which the text engine's worker
/// proves off this thread, to land.
///
/// It counts its waits of 1 ms and reads no clock. A stop of the whole
/// process, such as a quiet fence's `SIGSTOP`, adds no wait, however long
/// it lasts; a table that never lands still fails, after 60,000 waits.
///
/// # Panics
///
/// When the table has not landed after 60,000 waits, or when
/// `phases` has no text engine.
pub fn wait_for_numeric(phases: &mut Phases, figures: StyleId) {
    for _ in 0..NUMERIC_WAITS {
        let engine = phases.text_mut().expect("text engine installed");
        engine.drain_numeric();
        if engine.numeric(figures).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the numeric table did not land in {NUMERIC_WAITS} waits of 1 ms");
}

/// The table's tick, mounted and settled (see the module doc).
pub struct TickLoad {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<ShelfState>,
    tick: i64,
    min_glyphs: u32,
    quads: u32,
}

impl TickLoad {
    /// [`Self::with_arm`] for [`Arm::Plain`].
    ///
    /// # Panics
    ///
    /// As [`Self::with_arm`].
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::with_arm(theme, fonts, Arm::Plain)
    }

    /// Mount the table for `arm` under `theme` with `fonts`, run its first
    /// frame, and wait for its figures' numeric table to land,
    /// so no step measures that wait.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]).
    #[must_use]
    pub fn with_arm(theme: &Theme, fonts: Arc<FontLibrary>, arm: Arm) -> Self {
        // 50 shown slots spread across the 256 keys (0, 5, 10, ..., 245).
        let slots = (0..u32::from(VISIBLE_SLOTS)).map(|i| Slot::row(i * 5));
        let (phases, delta, state) = mount(theme, fonts, arm, VISIBLE_SLOTS, slots, (960, 1_100));
        let labels = if arm == Arm::Actions {
            u32::from(VISIBLE_SLOTS) * ACTION_GLYPHS
        } else {
            0
        };
        Self {
            phases,
            delta,
            state,
            tick: 1,
            min_glyphs: MIN_GLYPHS + labels,
            quads: if arm == Arm::Alerts { ALERT_QUADS } else { 0 },
        }
    }

    /// One tick: [`Self::apply`], then [`Self::frame`]. Returns the frame's
    /// Paint visits (50).
    ///
    /// # Panics
    ///
    /// As [`Self::frame`].
    #[inline]
    pub fn step(&mut self) -> u64 {
        self.apply();
        self.frame()
    }

    /// The tick's applies: 256 `edit_if` writes (50 shown rows, 206 not
    /// shown), each changing its row. Counted apart from the frame when the
    /// tick's cost is split.
    #[inline]
    pub fn apply(&mut self) {
        let tick = self.tick;
        self.tick = tick.wrapping_add(1);
        let mut lease = self.phases.lease();
        lease.update(self.state, |s, marks| {
            for (k, cell) in s.rows.iter_mut().enumerate() {
                let delta = ((tick + k as i64) & 3) + 1;
                cell.edit_if(marks, |r| {
                    r.low = 10_000 + (k as i64) * 5 + delta;
                    r.high = r.low + 10;
                    r.mid = r.low + 5;
                    r.change = (delta - 2) * 10;
                    // One more a tick, wrapping within four digits.
                    r.units = 1_000 + (r.units - 999) % 9_000;
                    r.sign = if (tick + k as i64) & 1 == 0 { 1 } else { -1 };
                    ((), true)
                });
            }
        });
    }

    /// The tick's frame, after [`Self::apply`]. Returns its Paint visits
    /// (50).
    ///
    /// # Panics
    ///
    /// If the frame ran any Build, Measure, Place or Props visit, did not
    /// repaint exactly the 50 shown slots into 50 segments, or drew fewer
    /// than `MIN_GLYPHS` glyphs (and, with row actions, each slot's label
    /// glyphs), or drew other than its arm's quads (10 alert fills with
    /// alerts, none otherwise).
    #[inline]
    pub fn frame(&mut self) -> u64 {
        let before = self.phases.visits();
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let v = self.phases.visits().since(before);
        assert_eq!(v.lane(BUILD), 0, "tick must run 0 Build");
        assert_eq!(v.lane(MEASURE), 0, "tick must run 0 Measure");
        assert_eq!(v.lane(PLACE), 0, "tick must run 0 Place");
        assert_eq!(v.lane(PROPS), 0, "tick must run 0 Props");
        assert_eq!(
            v.lane(PAINT),
            u64::from(VISIBLE_SLOTS),
            "tick must repaint exactly the 50 visible slots"
        );
        assert_eq!(
            self.delta.segments().len(),
            usize::from(VISIBLE_SLOTS),
            "tick must emit exactly 50 painted slot segments"
        );
        let glyphs: u32 = (self.delta.segments().iter())
            .flat_map(|write| self.delta.runs_of(write))
            .filter(|run| run.kind == KindId::Glyph)
            .map(|run| run.count)
            .sum();
        assert!(
            glyphs >= self.min_glyphs,
            "tick must draw every shown figure: {glyphs} glyphs, at least {}",
            self.min_glyphs
        );
        let quads: u32 = (self.delta.segments().iter())
            .flat_map(|write| self.delta.runs_of(write))
            .filter(|run| run.kind == KindId::Quad)
            .map(|run| run.count)
            .sum();
        assert_eq!(quads, self.quads, "tick must draw its arm's quads");
        v.lane(PAINT)
    }
}

/// The keys [`ArrowLoad`]'s table shows, one a slot.
const ARROW_KEYS: u16 = 64;
/// The lowest and highest keys its cursor walks: away from both ends, so
/// the offset never reaches 0 and the head never repaints.
const ARROW_WALK: (u32, u32) = (12, 38);
/// The rows its viewport shows.
const ARROW_ROWS: u32 = 10;
/// The reveal's margin, in rows.
const ARROW_MARGIN: u32 = 2;

/// The table's arrow, mounted and settled (see the module doc).
pub struct ArrowLoad {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<ShelfState>,
    /// The selection node: the one node each step repaints.
    selection: NodeId,
    key: u32,
    down: bool,
    /// The top shown row, as the 2-row reveal must leave it.
    top: u32,
}

/// The first node in `phases` whose body is a `B`, depth first.
fn find_body<B: kui_core::phase::Body>(phases: &Phases) -> Option<NodeId> {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            return Some(node);
        }
        stack.extend(
            nodes
                .children(node)
                .into_iter()
                .flat_map(|kids| kids.iter()),
        );
    }
    None
}

impl ArrowLoad {
    /// Mount the plain table with 64 slots over keys 0 to 63, 10 rows shown,
    /// under `theme` with `fonts`; select key 20 and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]).
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let slots = (0..u32::from(ARROW_KEYS)).map(Slot::row);
        // The head and 10 rows of 20 points.
        let (phases, delta, state) = mount(theme, fonts, Arm::Plain, ARROW_KEYS, slots, (960, 220));
        let selection = find_body::<crate::table::SelectionBody<ShelfState>>(&phases)
            .expect("the table mounts its selection node");
        let mut load = Self {
            phases,
            delta,
            state,
            selection,
            key: 20,
            down: true,
            // Key 20 revealed from the top: 2 rows below it.
            top: 20 + ARROW_MARGIN + 1 - ARROW_ROWS,
        };
        load.select();
        load.delta.reset();
        load.phases.frame(false, &mut load.delta);
        load
    }

    fn select(&mut self) {
        let key = self.key;
        let mut lease = self.phases.lease();
        lease.update(self.state, |s, marks| {
            let _ = s.table.select(marks, Some(key), 0);
        });
    }

    /// One arrow: select the next key from code, then run the frame. Returns
    /// the frame's Paint visits (1).
    ///
    /// # Panics
    ///
    /// If the frame ran any Build, Measure or Place visit, other than the
    /// port's and its bar's Props (2) exactly when the reveal scrolls, or did
    /// not repaint exactly the selection node into one segment.
    #[inline]
    pub fn step(&mut self) -> u64 {
        if self.key >= ARROW_WALK.1 {
            self.down = false;
        } else if self.key <= ARROW_WALK.0 {
            self.down = true;
        }
        self.key = if self.down {
            self.key + 1
        } else {
            self.key - 1
        };
        self.select();
        // The reveal keeps the selected row 2 rows inside the viewport.
        let top = self.top.clamp(
            self.key + ARROW_MARGIN + 1 - ARROW_ROWS,
            self.key - ARROW_MARGIN,
        );
        let props = if top == self.top { 0 } else { 2 };
        self.top = top;

        let before = self.phases.visits();
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let v = self.phases.visits().since(before);
        assert_eq!(v.lane(BUILD), 0, "arrow must run 0 Build");
        assert_eq!(v.lane(MEASURE), 0, "arrow must run 0 Measure");
        assert_eq!(v.lane(PLACE), 0, "arrow must run 0 Place");
        assert_eq!(
            v.lane(PROPS),
            props,
            "arrow must run the port's and its bar's Props exactly when it scrolls"
        );
        assert_eq!(
            v.lane(PAINT),
            1,
            "arrow must repaint only the selection node"
        );
        let segments = self.delta.segments();
        assert!(
            segments.len() == 1 && segments[0].id.index() == self.selection.index(),
            "arrow must emit only the selection node's segment"
        );
        v.lane(PAINT)
    }
}

/// The pool the scroll and shift loads mount: larger than the window they
/// show (10 rows, 2 rows of overscan each side), smaller than their rows.
const POOL: u16 = 24;
/// The shift load's rows.
const SHIFT_ROWS: u32 = 1_000;
/// The row the step load starts from and turns back to.
const STEP_FROM: u32 = 300;
/// The steps of 2 rows the step load takes each way.
const STEP_RUN: u32 = 100;

/// A scroll inside the realized window of a keyed table past its pool.
///
/// Design 1.5 §6.1's `table/scroll_in_window_*`: a 24-slot table over
/// `count` keyed rows, 10 rows shown, at its middle. Each
/// [`ScrollLoad::step`] scrolls it 1 point down or up, by turns, and runs the
/// frame, which writes the port's and its bar's rows and nothing else: no
/// slot is re-keyed and none paints.
pub struct ScrollLoad {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<ShelfState>,
    frame: u32,
}

impl ScrollLoad {
    /// Mount the plain table over `count` rows (keys `0..count`), scroll it
    /// to its middle row and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or the middle
    /// row is not reached.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>, count: u32) -> Self {
        let slots = (0..count).map(Slot::row);
        let (mut phases, mut delta, state) =
            mount(theme, fonts, Arm::Plain, POOL, slots, (960, 220));
        // To the middle row, a whole step (2 rows) from the window's edges.
        let middle = count / 2 - count / 2 % 2;
        #[expect(clippy::cast_precision_loss, reason = "rows under 2^24")]
        let dy = middle as f32 * ROW_H;
        phases.lease().update(state, |s, marks| {
            let _ = s
                .table
                .scroll_rows_by(marks, kui_widgets::ScrollAxes::Vertical, [0.0, dy]);
        });
        delta.reset();
        phases.frame(false, &mut delta);
        {
            let lease = phases.lease();
            let at = lease.state(state).expect("shelf").table.pos(&lease);
            assert_eq!(at.row, middle, "the load scrolls to its middle row");
        }
        delta.reset();
        phases.frame(false, &mut delta);
        Self {
            phases,
            delta,
            state,
            frame: 0,
        }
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
        self.phases.lease().update(self.state, |s, marks| {
            let _ = s
                .table
                .scroll_rows_by(marks, kui_widgets::ScrollAxes::Vertical, [0.0, dy]);
        });
        let before = self.phases.visits();
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let v = self.phases.visits().since(before);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
            [0; 4],
            "a scroll inside the window runs no Build, Measure, Place or Paint"
        );
        assert_eq!(v.lane(PROPS), 2, "the port's Props and the bar's");
        assert_eq!(
            self.delta.rows().len(),
            2,
            "the port's row and the bar's written"
        );
        v.lane(PROPS)
    }
}

/// A publication that shifts every position by one.
///
/// Design 1.5 §6.1's `table/sorted_shift_1`: a 24-slot table over 1,000
/// keyed rows, 10 rows shown, at its top with no pointer. Each [`ShiftLoad::step`] writes, by
/// turns, the rows with a new key above them and the rows without it, then
/// runs the frame: the rows a slot shows move, and at most 2 slots are
/// re-keyed (the row that enters the window and the one that leaves it), so
/// at most 2 slots repaint. [`ShiftLoad::anchored`] runs it scrolled to row
/// 500, where the write anchors on the top row's key (its pass over the
/// rows): the rows on screen stay, and at most 2 overscan slots are re-keyed
/// (the window moves by whole steps of 2 rows, the top by one).
pub struct ShiftLoad {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<ShelfState>,
    plain: Vec<Slot>,
    shifted: Vec<Slot>,
    frame: u32,
    /// The top row a step must leave, by turns (`[plain, shifted]`).
    top: [u32; 2],
}

impl ShiftLoad {
    /// Mount the plain table over keys `0..1,000` at its top, and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]).
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::at(theme, fonts, 0)
    }

    /// [`Self::new`], scrolled to row 500 and settled: each write anchors.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or row 500 is
    /// not reached.
    #[must_use]
    pub fn anchored(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        Self::at(theme, fonts, SHIFT_ROWS / 2)
    }

    fn at(theme: &Theme, fonts: Arc<FontLibrary>, row: u32) -> Self {
        let plain: Vec<Slot> = (0..SHIFT_ROWS).map(Slot::row).collect();
        let shifted: Vec<Slot> = std::iter::once(SHIFT_ROWS)
            .chain(0..SHIFT_ROWS - 1)
            .map(Slot::row)
            .collect();
        let (mut phases, mut delta, state) = mount(
            theme,
            fonts,
            Arm::Plain,
            POOL,
            plain.iter().copied(),
            (960, 220),
        );
        if row > 0 {
            scroll_to_row(&mut phases, &mut delta, state, row);
        }
        // Scrolled, the shifted write keeps key `row` at the top: its
        // position moves down by the new row above it.
        let top = if row > 0 { [row, row + 1] } else { [0, 0] };
        Self {
            phases,
            delta,
            state,
            plain,
            shifted,
            frame: 0,
            top,
        }
    }

    /// One shifting publication, then the frame. Returns the frame's Paint
    /// visits: Rows (its fills go by position) and the slots re-keyed, at
    /// most 3. The rows are alike, so a re-keyed slot repaints the same
    /// records and writes no segment: the visits, not the segments, count
    /// it.
    ///
    /// # Panics
    ///
    /// If the frame ran a Build or a Measure, or more than 3 Paints, or the
    /// top row moved (at the top) or left its screen row (scrolled).
    #[inline]
    pub fn step(&mut self) -> u64 {
        let (rows, top) = if self.frame.is_multiple_of(2) {
            (&self.shifted, self.top[1])
        } else {
            (&self.plain, self.top[0])
        };
        self.frame = self.frame.wrapping_add(1);
        self.phases.lease().update(self.state, |s, marks| {
            s.table.set_rows(marks, rows.iter().copied());
        });
        let before = self.phases.visits();
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let v = self.phases.visits().since(before);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE)],
            [0, 0],
            "a shift builds and measures nothing"
        );
        assert!(
            v.lane(PAINT) <= 3,
            "{} Paints on a shift: Rows and at most 2 slots",
            v.lane(PAINT)
        );
        let lease = self.phases.lease();
        let at = lease.state(self.state).expect("shelf").table.pos(&lease);
        assert_eq!(
            at.row, top,
            "a shift at the top keeps the top; scrolled, the top row's key"
        );
        v.lane(PAINT)
    }
}

/// Scroll the table to `row` and settle.
fn scroll_to_row(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    state: StateId<ShelfState>,
    row: u32,
) {
    #[expect(clippy::cast_precision_loss, reason = "rows under 2^24")]
    let dy = row as f32 * ROW_H;
    phases.lease().update(state, |s, marks| {
        let _ = s
            .table
            .scroll_rows_by(marks, kui_widgets::ScrollAxes::Vertical, [0.0, dy]);
    });
    delta.reset();
    phases.frame(false, delta);
    {
        let lease = phases.lease();
        let at = lease.state(state).expect("shelf").table.pos(&lease);
        assert_eq!(at.row, row, "the load scrolls to row {row}");
    }
    delta.reset();
    phases.frame(false, delta);
}

/// A scroll of one window step (2 rows) at a time past the pool.
///
/// A 24-slot table over 1,000 keyed rows, 10 rows shown, from row 300. Each
/// [`StepLoad::step`] scrolls 2 rows, 100 steps down and then 100 back, and
/// runs the frame: the window moves a step at a time, so at most 2 rows
/// enter and 2 leave, and at most 2 slots are re-keyed and repaint (none
/// at a turn, inside the window's slack). Nothing builds or measures (Rows'
/// Measure reads only which slots are live).
pub struct StepLoad {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<ShelfState>,
    frame: u32,
}

impl StepLoad {
    /// Mount the plain table over keys `0..1,000` at row 300, and settle.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land ([`wait_for_numeric`]), or row 300 is
    /// not reached.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
        let (mut phases, mut delta, state) = mount(
            theme,
            fonts,
            Arm::Plain,
            POOL,
            (0..SHIFT_ROWS).map(Slot::row),
            (960, 220),
        );
        scroll_to_row(&mut phases, &mut delta, state, STEP_FROM);
        Self {
            phases,
            delta,
            state,
            frame: 0,
        }
    }

    /// One scroll of a window step, then the frame. Returns the frame's
    /// Paint visits: Rows (its fills go by position) and the slots re-keyed,
    /// at most 3. The rows are alike, so a re-keyed slot repaints the same
    /// records and writes no segment: the visits, not the segments, count it.
    ///
    /// # Panics
    ///
    /// If the frame ran a Build or a Measure, or more than 3 Paints, or the
    /// scroll did not land on its row.
    #[inline]
    pub fn step(&mut self) -> u64 {
        let k = self.frame % STEP_RUN + 1;
        let (dy, row) = if (self.frame / STEP_RUN).is_multiple_of(2) {
            (2.0 * ROW_H, STEP_FROM + 2 * k)
        } else {
            (-2.0 * ROW_H, STEP_FROM + 2 * (STEP_RUN - k))
        };
        self.frame = self.frame.wrapping_add(1);
        self.phases.lease().update(self.state, |s, marks| {
            let _ = s
                .table
                .scroll_rows_by(marks, kui_widgets::ScrollAxes::Vertical, [0.0, dy]);
        });
        let before = self.phases.visits();
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let v = self.phases.visits().since(before);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE)],
            [0, 0],
            "a step builds and measures nothing"
        );
        assert!(
            v.lane(PAINT) <= 3,
            "{} Paints on a step: Rows and at most 2 slots",
            v.lane(PAINT)
        );
        let lease = self.phases.lease();
        let at = lease.state(self.state).expect("shelf").table.pos(&lease);
        assert_eq!(at.row, row, "the step lands on its row");
        v.lane(PAINT)
    }
}
