//! The frames of `kui-render-bench ab`'s `core/` workloads. Not API.
//!
//! The timing check builds base's copy of the tool's workloads against
//! head's crates, so a workload that called the cells' constructors and
//! reads itself would stop building when a PR changes them. The workloads
//! call these loads instead: a PR that changes the cells, the phases or
//! layout changes the bodies here, and the check measures it as a product
//! change.

use std::sync::Arc;
use std::time::Instant;

use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};

use crate::cells::{Changes, Latest, LatestTx, Local, Rows, Shared, SharedTx};
use crate::inbox::{Budget, Inbox, InboxTx, Overflow};
use crate::input::{Input, Pending, Point, Stamp};
use crate::layout::{Constraints, Flex, Grid, ParentData, Size, Track};
use crate::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use crate::phase::{
    Body, BuildCx, Config, Marks, MeasureCx, PaintCx, Phases, PlaceCx, Rd, StateId, TextConfig,
    lane,
};
use crate::slots::At;
use crate::visits::Visits;

/// Ticks pushed and drained per [`CellStore`] frame.
const BURST: u64 = 64;

/// `core/cell_store`'s cells and frame.
///
/// Per frame: a store of each cell kind, one inbox burst of 64 ticks
/// pushed, the window's drain (the changed bits taken and the rows
/// captured), a read of each cell (the local's edit marked, the others
/// from their rows), and the burst drained whole. Writer and reader run on
/// the calling thread, and the wake does nothing.
pub struct CellStore {
    rows: Rows,
    marks: Marks,
    local: Local<[u64; 4]>,
    latest: Latest<(f64, u64)>,
    latest_tx: LatestTx<(f64, u64)>,
    shared: Shared<Vec<u64>>,
    shared_tx: SharedTx<Vec<u64>>,
    inbox: Inbox<(u64, u64)>,
    inbox_tx: InboxTx<(u64, u64)>,
    sum: u64,
}

impl CellStore {
    /// The cells, each written once by its constructor.
    #[must_use]
    pub fn new() -> Self {
        let changes = Changes::new(64, || {});
        // A local's source id starts past the cells' (a window's
        // `Config::cells`).
        let local = Local::tracked([0_u64; 4], 64);
        let (latest, latest_tx) = Latest::new(&changes, (0.0_f64, 0_u64));
        let (shared, shared_tx) = Shared::new(&changes, vec![0_u64; 64]);
        let (inbox, inbox_tx) = Inbox::new(&changes, 256, Overflow::Block);
        Self {
            rows: Rows::new(&changes),
            marks: Marks::new(),
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            inbox,
            inbox_tx,
            sum: 0,
        }
    }

    /// Frame `k`; returns the running sum of what it read.
    ///
    /// # Panics
    ///
    /// Never: the inbox stays open while `self` lives.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let Self {
            rows,
            marks,
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            inbox,
            inbox_tx,
            sum,
        } = self;
        local.edit(marks, |value| value[0] = k);
        latest_tx.store((k as f64, k));
        shared_tx.store_with(|old| {
            let mut rows = old.unwrap_or_default();
            rows.clear();
            rows.resize(64, k);
            rows
        });
        for tick in 0..BURST {
            inbox_tx.push((k, tick)).expect("the inbox is open");
        }
        rows.take(|id| *sum = sum.wrapping_add(id.index() as u64));
        *sum = sum.wrapping_add(local.value()[0]);
        *sum = sum.wrapping_add(rows.latest(latest).1);
        *sum = sum.wrapping_add(rows.shared(shared)[63]);
        inbox.drain(Budget::UNLIMITED, |(_, tick)| {
            *sum = sum.wrapping_add(*tick)
        });
        marks.clear();
        *sum
    }
}

impl Default for CellStore {
    fn default() -> Self {
        Self::new()
    }
}

/// `core/cell_store_equal`'s cells and frame.
///
/// Per frame: a store of each value cell kind, each equal to the cell's
/// value (a `Local` set, a `Latest` store, and a `Shared` store of 64
/// words refilled in a recycled buffer and compared whole), the window's
/// drain, which finds nothing changed, and a read of each cell. An equal
/// store marks nothing, so the frame is the compares, the empty drain and
/// the reads. Writer and reader run on the calling thread.
pub struct CellStoreEqual {
    rows: Rows,
    marks: Marks,
    local: Local<[u64; 4]>,
    latest: Latest<(f64, u64)>,
    latest_tx: LatestTx<(f64, u64)>,
    shared: Shared<Vec<u64>>,
    shared_tx: SharedTx<Vec<u64>>,
    sum: u64,
}

/// The value every [`CellStoreEqual`] store writes.
const EQUAL: u64 = 7;

impl CellStoreEqual {
    /// The cells, each holding the value every frame stores, each with its
    /// row from a first read.
    #[must_use]
    pub fn new() -> Self {
        let changes = Changes::new(64, || {});
        let local = Local::tracked([EQUAL; 4], 64);
        let (latest, latest_tx) = Latest::new(&changes, (EQUAL as f64, EQUAL));
        let (shared, shared_tx) = Shared::new(&changes, vec![EQUAL; 64]);
        let rows = Rows::new(&changes);
        let sum = rows.latest(&latest).1 + rows.shared(&shared)[63];
        Self {
            rows,
            marks: Marks::new(),
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            sum,
        }
    }

    /// Frame `k`; returns the running sum of what it read.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let Self {
            rows,
            marks,
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            sum,
        } = self;
        local.set(marks, [EQUAL; 4]);
        latest_tx.store((EQUAL as f64, EQUAL));
        // The equal value stays in the free slot, which hands it back
        // next frame: after the first frame nothing allocates.
        shared_tx.store_with(|old| {
            let mut value = old.unwrap_or_default();
            value.clear();
            value.resize(64, EQUAL);
            value
        });
        rows.take(|id| *sum = sum.wrapping_add(id.index() as u64));
        *sum = sum.wrapping_add(local.value()[0]);
        *sum = sum.wrapping_add(rows.latest(latest).1);
        *sum = sum.wrapping_add(rows.shared(shared)[63]);
        *sum = sum.wrapping_add(k);
        marks.clear();
        *sum
    }
}

impl Default for CellStoreEqual {
    fn default() -> Self {
        Self::new()
    }
}

/// `core/rows_*`'s cells, rows and frame.
///
/// A window's cell rows over `cells` cells, half `Latest` (one word) and
/// half `Shared`, each with its row from a first read. Per frame, `stored`
/// cells of each kind are stored, the drain captures them, and each changed
/// cell is read twice from its row.
pub struct RowsLoad {
    latest: Vec<Latest<u64>>,
    latest_tx: Vec<LatestTx<u64>>,
    shared: Vec<Shared<[u64; 8]>>,
    shared_tx: Vec<SharedTx<[u64; 8]>>,
    rows: Rows,
    stored: usize,
    sum: u64,
}

impl RowsLoad {
    /// `cells` cells (an even number), `stored` of each kind stored a frame.
    #[must_use]
    pub fn new(cells: usize, stored: usize) -> Self {
        let changes = Changes::new(cells, || {});
        let half = cells / 2;
        // No starting value equals a later store, which would skip it.
        let (latest, latest_tx): (Vec<_>, Vec<_>) =
            (0..half).map(|_| Latest::new(&changes, u64::MAX)).unzip();
        let (shared, shared_tx): (Vec<_>, Vec<_>) = (0..half)
            .map(|_| Shared::new(&changes, [u64::MAX; 8]))
            .unzip();
        let rows = Rows::new(&changes);
        let mut sum = 0_u64;
        for (latest, shared) in latest.iter().zip(&shared) {
            sum = sum.wrapping_add(rows.latest(latest) ^ rows.shared(shared)[7]);
        }
        Self {
            latest,
            latest_tx,
            shared,
            shared_tx,
            rows,
            stored,
            sum,
        }
    }

    /// Frame `k`; returns the running sum of what it read.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let half = self.latest.len();
        let first = k as usize * self.stored;
        let mut sum = self.sum;
        for n in 0..self.stored {
            let cell = (first + n) % half;
            self.latest_tx[cell].store(k);
            self.shared_tx[cell].store([k; 8]);
        }
        self.rows
            .take(|id| sum = sum.wrapping_add(id.index() as u64));
        for _ in 0..2 {
            for n in 0..self.stored {
                let cell = (first + n) % half;
                sum = sum
                    .wrapping_add(self.rows.latest(&self.latest[cell]))
                    .wrapping_add(self.rows.shared(&self.shared[cell])[7]);
            }
        }
        self.sum = sum;
        sum
    }
}

/// `core/layout_*`'s rows: a `Flex` column of this many rows.
const ROWS: usize = 32;
/// Each row's children: a flex leaf first, then fixed bars.
const BARS: usize = 31;

crate::state! {
    /// The toggled bar's width.
    struct Width {
        width: Local<f32>,
    }
}

/// A bar `width` wide (the toggled one: its state's width), 12 tall,
/// within its constraints; the flex leaf takes its share.
struct Bar {
    width: f32,
    toggled: Option<StateId<Width>>,
}

impl Body for Bar {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let width = self
            .toggled
            .map_or(self.width, |st| *rd.local(&rd.state(st).width));
        cx.constraints().constrain(Size::new(width, 12.0))
    }
}

/// Which `core/layout_*` workload a [`LayoutLoad`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutStep {
    /// `core/layout_leaf_1k`: one bar 20 or 27 wide by turns.
    Leaf,
    /// `core/layout_resize_1k`: the viewport one device pixel wider each
    /// frame, from 800 to 1823 and round again.
    Resize,
}

/// `core/layout_*`'s window and frame.
///
/// A window of 1,026 nodes at scale 1: its root, a `Flex` column, and 32
/// `Flex` rows under it, each of a flex leaf and 30 bars 20 wide; one
/// bar, in the first row, reads its width from a state. Per frame,
/// [`LayoutStep::Leaf`] sets that width to 20 or 27 by turns: the bar,
/// its row (whose size is its max: the cutoff) and the row's flex leaf,
/// whose share it changes, run Measure, and the row places its children.
/// [`LayoutStep::Resize`] widens the viewport by a device pixel (W5's
/// step): every row and its flex leaf run, nested in the column's run,
/// and the bars' commits hit. Then the frame runs Build to Props.
pub struct LayoutLoad {
    phases: Phases,
    delta: FrameDelta,
    step: LayoutStep,
    toggled: StateId<Width>,
    flex: NodeId,
}

impl LayoutLoad {
    /// The window, after its first frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn new(step: LayoutStep) -> Self {
        let config = Config {
            nodes: 1 + 1 + ROWS * (1 + BARS),
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 1.0);
        let spec = MountSpec::new(NodeKind::new(1));
        let (toggled, flex) = {
            let mut lease = phases.lease();
            let toggled = lease.insert_state(|cx| Width {
                width: cx.local(20.0),
            });
            let root = lease.root();
            let column = lease
                .mount(Some(root), At::End, spec, Flex::column())
                .expect("a mount");
            let mut flex = None;
            for row in 0..ROWS {
                let row_id = lease
                    .mount(Some(column), At::End, spec, Flex::row())
                    .expect("a mount");
                let leaf = Bar {
                    width: 0.0,
                    toggled: None,
                };
                let leaf = lease
                    .mount(Some(row_id), At::End, spec, leaf)
                    .expect("a mount");
                lease
                    .set_parent_data(leaf, ParentData::flex(1))
                    .expect("mounted");
                flex.get_or_insert(leaf);
                for bar in 1..BARS {
                    let bar = Bar {
                        width: 20.0,
                        toggled: (row == 0 && bar == 1).then_some(toggled),
                    };
                    lease
                        .mount(Some(row_id), At::End, spec, bar)
                        .expect("a mount");
                }
            }
            (toggled, flex.expect("a row"))
        };
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity {
                arena_bytes: 4 << 10,
                segments: 8,
                runs: 8,
                edits: 8,
                ids: 8,
            }),
            step,
            toggled,
            flex,
        };
        load.frame(0);
        load
    }

    /// Frame `k`; returns the first row's flex leaf's width.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        match self.step {
            LayoutStep::Leaf => {
                let width = if k.is_multiple_of(2) { 20.0 } else { 27.0 };
                self.phases
                    .lease()
                    .update(self.toggled, |state, marks| state.width.set(marks, width));
            }
            LayoutStep::Resize => {
                let width = 800 + (k % 1_024) as u32;
                self.phases.set_viewport(width, 600, 1.0);
            }
        }
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.rect(self.flex).map_or(0, |rect| rect[2] as u64)
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }
}

/// `core/layout_grid_auto_1k`'s auto columns.
const GRID_COLUMNS: usize = 8;
/// Its rows: 1,024 cells.
const GRID_ROWS: usize = 128;

/// `core/layout_grid_auto_1k`'s window and frame.
///
/// A window of 1,026 nodes at scale 1: its root and a `Grid` of 8 auto
/// columns, 4 apart, of 128 bars each, 12 tall and 16 to 22 wide by their
/// row; the first column's first bar reads its width from a state. Per
/// frame that width is set to 20 or 27 by turns, so its column is 22 or 27
/// wide: the bar runs in place, its mark walks to the grid (a dry run
/// measured it), and the grid asks each of its 1,024 bars its width under
/// an unbounded width (1,024 dry runs, design §8's named cost), commits
/// the first column's 128 under its new width, hits the rest and places
/// them all. Then the frame runs Build to Props.
pub struct GridLoad {
    phases: Phases,
    delta: FrameDelta,
    toggled: StateId<Width>,
    cell: NodeId,
}

impl GridLoad {
    /// The window, after its first frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn new() -> Self {
        let config = Config {
            nodes: 1 + 1 + GRID_COLUMNS * GRID_ROWS,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 1.0);
        let spec = MountSpec::new(NodeKind::new(1));
        let (toggled, cell) = {
            let mut lease = phases.lease();
            let toggled = lease.insert_state(|cx| Width {
                width: cx.local(20.0),
            });
            let root = lease.root();
            let grid = Grid::new([Track::Auto; GRID_COLUMNS], 4.0);
            let grid = lease
                .mount(Some(root), At::End, spec, grid)
                .expect("a mount");
            let mut cell = None;
            for index in 0..GRID_COLUMNS * GRID_ROWS {
                let row = index / GRID_COLUMNS;
                let bar = Bar {
                    width: 16.0 + (row % 7) as f32,
                    toggled: (index == 0).then_some(toggled),
                };
                let bar = lease
                    .mount(Some(grid), At::End, spec, bar)
                    .expect("a mount");
                if index == GRID_COLUMNS {
                    cell = Some(bar);
                }
            }
            (toggled, cell.expect("a second row"))
        };
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity {
                arena_bytes: 4 << 10,
                segments: 8,
                runs: 8,
                edits: 8,
                ids: 8,
            }),
            toggled,
            cell,
        };
        load.frame(0);
        load
    }

    /// Frame `k`; returns the first column's width.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let width = if k.is_multiple_of(2) { 20.0 } else { 27.0 };
        self.phases
            .lease()
            .update(self.toggled, |state, marks| state.width.set(marks, width));
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.rect(self.cell).map_or(0, |rect| rect[2] as u64)
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }
}

impl Default for GridLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// `core/layout_text_*`'s labels, in one column.
const LABELS: usize = 1_000;
/// Every tenth label shows a price, which ticks (10 % of the labels).
const TICK_EVERY: usize = 10;
/// Every hundredth label, from the 55th, shows a long note that wraps (10
/// labels, none of them a price's).
const NOTE_EVERY: usize = 100;
/// The first note's index.
const NOTE_AT: usize = 55;
/// The prices a tick frame cycles through, a cent apart, so warm frames
/// find every price's shape cached.
const PRICES: u64 = 64;
/// A note's text after its number: wider than the widest viewport the
/// resize variant reaches, so every note wraps at every step.
const NOTE: &str = "Fills arrive in bursts at the open, and the book thins out by \
    midday: the spread widens, the depth on each side falls away, and a \
    resting order that sat comfortably inside the touch now finds itself \
    alone at the top of the queue. The ladder keeps every level on its own \
    row, so a price that moves a cent moves one label and nothing else, \
    while this note wraps across lines that move only when the window does.";

crate::state! {
    /// The ticking labels' price, in cents.
    struct Tick {
        cents: Local<u64>,
    }
}

/// What a [`TextLabel`] shows.
#[derive(Debug, Clone, Copy)]
enum Shows {
    /// Its price: the tick's cents plus its index, read in Measure and
    /// Paint.
    Price(StateId<Tick>),
    /// A numbered note that wraps.
    Note,
    /// Its name and number, one line.
    Name,
}

/// One of `core/layout_text_*`'s labels: its text's size, measured
/// through the window's engine at the column's width.
struct TextLabel {
    index: u32,
    style: StyleId,
    shows: Shows,
}

impl Body for TextLabel {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (index, style) = (self.index, self.style);
        let size = match self.shows {
            Shows::Price(tick) => {
                let cents = *rd.local(&rd.state(tick).cents) + u64::from(index);
                cx.text_args(format_args!("{}.{:02}", cents / 100, cents % 100), style)
            }
            Shows::Note => cx.text_args(format_args!("Note {index}: {NOTE}"), style),
            Shows::Name => cx.text_args(format_args!("Label {index}"), style),
        };
        size.size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        if let Shows::Price(tick) = self.shows {
            let _ = rd.local(&rd.state(tick).cents);
        }
    }
}

/// Which `core/layout_text_*` workload a [`TextLoad`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStep {
    /// `core/layout_text_1k`: the prices tick a cent.
    Tick,
    /// `core/layout_text_resize_1k`: the viewport one device pixel wider
    /// each frame, from 800 to 1823 and round again.
    Resize,
    /// `core/layout_text_resize_seen_1k`: the viewport one of eight
    /// widths a device pixel apart (800 to 807), by turns, so after eight
    /// frames every width's shapes are cached.
    ResizeSeen,
}

/// `core/layout_text_*`'s window and frame (F-211c).
///
/// A window of 1,002 nodes at scale 1: its root, a `Flex` column, and
/// 1,000 labels in it, measured through the window's text engine (IBM
/// Plex Sans 13). A hundred show a price, a cent apart by label, ten a
/// numbered note that wraps, and the rest their name, on one line.
/// [`TextStep::Tick`] moves the price a cent each frame, through 64 prices:
/// the hundred price labels run Measure and Paint, at the same width and
/// size (the digits are tabular), so the climb stops at each label and the
/// column runs nothing; warm, every shape is a cache hit.
/// [`TextStep::Resize`] widens the viewport by a device pixel: the column
/// commits every label under its new width, the one-line labels hit their
/// unbounded shape, each note is shaped at the new width, and every label
/// runs its Paint (a new width, at an unchanged size for the one-line
/// labels). [`TextStep::ResizeSeen`] does the same over eight widths seen
/// before, so every note's shape is a hit too: kui-core's share of the
/// frame alone. Then the frame runs Build to Props.
pub struct TextLoad {
    phases: Phases,
    delta: FrameDelta,
    step: TextStep,
    tick: StateId<Tick>,
    note: NodeId,
    name: NodeId,
}

impl TextLoad {
    /// The window, with text in `fonts`, after its first frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn new(step: TextStep, fonts: Arc<FontLibrary>) -> Self {
        let mut styles = DeclaredStyles::new();
        let base = TextStyle::default().font_size(13.0);
        let (line, wrap) = (styles.declare(&base.max_lines(1)), styles.declare(&base));
        let config = Config {
            nodes: 2 + LABELS,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 1.0);
        let spec = MountSpec::new(NodeKind::new(1));
        let (tick, note, name) = {
            let mut lease = phases.lease();
            let tick = lease.insert_state(|cx| Tick {
                cents: cx.local(10_000),
            });
            let root = lease.root();
            let column = lease
                .mount(Some(root), At::End, spec, Flex::column())
                .expect("a mount");
            let (mut note, mut name) = (None, None);
            for index in 0..LABELS {
                let (shows, style) = if index % NOTE_EVERY == NOTE_AT {
                    (Shows::Note, wrap)
                } else if index.is_multiple_of(TICK_EVERY) {
                    (Shows::Price(tick), line)
                } else {
                    (Shows::Name, line)
                };
                let label = TextLabel {
                    index: index as u32,
                    style,
                    shows,
                };
                let label = lease
                    .mount(Some(column), At::End, spec, label)
                    .expect("a mount");
                match shows {
                    Shows::Note => note.get_or_insert(label),
                    Shows::Name => name.get_or_insert(label),
                    Shows::Price(_) => &label,
                };
            }
            (tick, note.expect("a note"), name.expect("a name"))
        };
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity {
                arena_bytes: 4 << 10,
                segments: 8,
                runs: 8,
                edits: 8,
                ids: 8,
            }),
            step,
            tick,
            note,
            name,
        };
        load.frame(0);
        load
    }

    /// Frame `k`; returns the first note's height.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        match self.step {
            TextStep::Tick => {
                let cents = 10_000 + k % PRICES;
                self.phases
                    .lease()
                    .update(self.tick, |state, marks| state.cents.set(marks, cents));
            }
            TextStep::Resize => {
                let width = 800 + (k % 1_024) as u32;
                self.phases.set_viewport(width, 600, 1.0);
            }
            TextStep::ResizeSeen => {
                let width = 800 + (k % 8) as u32;
                self.phases.set_viewport(width, 600, 1.0);
            }
        }
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.rect(self.note).map_or(0, |rect| rect[3] as u64)
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The first name label's height: one line (tests).
    #[must_use]
    pub fn line(&self) -> u64 {
        self.phases.rect(self.name).map_or(0, |rect| rect[3] as u64)
    }

    /// The shapes the window's engine has made, and those its cache has
    /// evicted to make room (tests and the timing check's notes).
    ///
    /// # Panics
    ///
    /// Never: the window has text.
    pub fn shapes(&mut self) -> (u64, u64) {
        let engine = self.phases.text_mut().expect("a window with text");
        (engine.counters().shape_invocations, engine.evictions())
    }
}

/// [`HitLoad`]'s tiles' pitch: 10 points and a 2-point gap.
const PITCH: f32 = 12.0;

/// A 10-point tile that takes the pointer.
struct Tile;

impl Body for Tile {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, 10.0)
    }
}

/// The root: its tiles in rows of `columns`, at [`PITCH`].
struct Board {
    columns: usize,
}

impl Body for Board {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(
                at,
                Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
            );
            child = cx.next_sibling(at);
        }
        cx.constraints().max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut k = 0;
        while let Some(at) = child {
            let (column, row) = (k % self.columns, k / self.columns);
            cx.place(at, column as f32 * PITCH, row as f32 * PITCH);
            k += 1;
            child = cx.next_sibling(at);
        }
    }
}

crate::state! {
    /// [`ReconcileLoad`]'s state.
    struct Siblings {
        /// The children's keys, in order.
        order: Local<Vec<u64>>,
        /// Each key's props, by key.
        props: Local<Vec<u64>>,
        /// Read by the list's Build alone: a re-run that changes no child.
        tick: Local<u64>,
        /// Read in Paint by key 0's child: a source of its own.
        own: Local<u64>,
    }
}

/// [`ReconcileLoad`]'s root: its Build names one child a key, in order,
/// bound to the key's props.
struct SiblingList {
    st: Option<StateId<Siblings>>,
}

impl Body for SiblingList {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Some(st) = self.st else {
            return;
        };
        let siblings = rd.state(st);
        rd.local(&siblings.tick);
        let props = rd.local(&siblings.props);
        let order = rd.local(&siblings.order);
        cx.children(|kids| {
            for &key in order {
                kids.child(key, props[key as usize], || Sibling::new(st, key))
                    .expect("the table holds every sibling");
            }
        });
    }
}

/// A child: its Paint reads its props; key 0's also reads
/// [`Siblings::own`], and its Build keeps one grandchild.
struct Sibling {
    st: StateId<Siblings>,
    key: u64,
    seen: u64,
}

impl Sibling {
    const fn new(st: StateId<Siblings>, key: u64) -> Self {
        Self { st, key, seen: 0 }
    }
}

impl Body for Sibling {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if self.key == 0 {
            let st = self.st;
            cx.children(|kids| {
                kids.child(0, 0_u64, || Sibling::new(st, u64::MAX))
                    .expect("the table holds the grandchild");
            });
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.seen = *rd.props::<u64>();
        if self.key == 0 {
            self.seen = self.seen.wrapping_add(*rd.local(&rd.state(self.st).own));
        }
    }
}

/// `core/pointer_1k`'s, `core/hit_100k`'s, `core/hit_100k_append`'s and
/// `core/hit_10k_move`'s window and frame.
///
/// A window whose root lays out `tiles` tiles that take the pointer, in
/// rows of `columns`, so its root keeps a hit index over them. Per frame:
/// one pointer move into a tile, its dispatch (the hit test, and the hover
/// chain's leave and enter), the frame, and the hover's re-test after the
/// present, which keeps the index. With `append`, each frame first mounts
/// one tile last by a lease, as a tape does, and the pointer stays over
/// the oldest tile: the hit tests the new tile alone (the tail rule), then
/// asks the index, and the re-test after the present extends the index by
/// the new leaf. With `order`, each frame first moves a tile by a lease, as
/// a drag that reorders a list does: 8 places down on an even frame, and
/// back on the odd one after.
pub struct HitLoad {
    phases: Phases,
    pending: Pending,
    delta: FrameDelta,
    tiles: usize,
    columns: usize,
    append: bool,
    /// The tiles in their first order, when the frames move them; empty
    /// otherwise.
    order: Vec<NodeId>,
    /// The one clock sample every dispatch takes.
    now: Instant,
}

impl HitLoad {
    /// `core/pointer_1k`: 1,000 tiles in rows of 32, the pointer moving to
    /// another tile each frame.
    #[must_use]
    pub fn pointer_1k() -> Self {
        Self::new(1_000, 32, false)
    }

    /// `core/hit_100k` (`append` false): a column of 100,000 tiles, the
    /// pointer moving to another each frame. `core/hit_100k_append`: one
    /// tile mounted last each frame, the pointer over the first.
    #[must_use]
    pub fn hit_100k(append: bool) -> Self {
        Self::new(100_000, 1, append)
    }

    /// `core/hit_10k_move`: a column of 10,000 tiles, one moved 8 places
    /// down and back on alternate frames, the pointer moving to another
    /// tile each frame.
    ///
    /// # Panics
    ///
    /// Never: the root has the tiles.
    #[must_use]
    pub fn hit_10k_move() -> Self {
        let mut load = Self::new(10_000, 1, false);
        let root = load.phases.root();
        let children = load.phases.nodes().children(root);
        load.order = children.expect("the root is mounted").iter().collect();
        load
    }

    /// The window, laid out once and its index kept.
    fn new(tiles: usize, columns: usize, append: bool) -> Self {
        // Room for every tile a run of appends mounts.
        let room = tiles + 8_192;
        let config = Config {
            cells: 64,
            nodes: room,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, Board { columns });
        let rows = u32::try_from(room / columns + 1).expect("a small board");
        let width = u32::try_from(columns).expect("a small board") * PITCH as u32;
        phases.set_viewport(width, rows * PITCH as u32, 1.0);
        let mut load = Self {
            phases,
            pending: Pending::new(),
            delta: FrameDelta::with_capacity(DeltaCapacity {
                arena_bytes: 4 << 10,
                segments: 8,
                runs: 8,
                edits: 8,
                ids: 8,
            }),
            tiles,
            columns,
            append,
            order: Vec::new(),
            now: Instant::now(),
        };
        for _ in 0..tiles {
            load.mount();
        }
        load.frame(0);
        load
    }

    fn mount(&mut self) {
        let root = self.phases.root();
        let spec = MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(1))
        };
        self.phases
            .lease()
            .mount(Some(root), At::End, spec, Tile)
            .expect("the root takes tiles");
    }

    /// Frame `k`; returns the hover chain's length plus whether it showed,
    /// summed into nothing the frame reads.
    ///
    /// # Panics
    ///
    /// Never: the root takes every mount.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        if self.append {
            self.mount();
        }
        if !self.order.is_empty() {
            self.move_tile(k);
        }
        let tile = if self.append {
            0
        } else {
            (k as usize).wrapping_mul(7_919) % self.tiles
        };
        let (column, row) = (tile % self.columns, tile / self.columns);
        // Two spots in the tile, so the pointer moves every frame.
        let at = Point::new(
            column as f32 * PITCH + 2.0 + (k % 2) as f32 * 4.0,
            row as f32 * PITCH + 5.0,
        );
        self.pending.push(Input::Move {
            at,
            stamp: Stamp::at(self.now),
        });
        self.phases.dispatch(&mut self.pending, self.now);
        let shown = self.phases.frame(false, &mut self.delta).shown;
        self.delta.reset();
        self.phases.rehover(self.now);
        u64::from(shown) + self.phases.hovered().count() as u64
    }

    /// Frame `k`'s move: on an even frame, the tile at a spread place `a`
    /// goes 8 places down; on the odd one after, back before the tile
    /// after `a`, which restores the first order.
    fn move_tile(&mut self, k: u64) {
        const PLACES: usize = 8;
        let a = ((k / 2) as usize).wrapping_mul(7_919) % (self.order.len() - PLACES - 1);
        let tile = self.order[a];
        let at = if k.is_multiple_of(2) {
            At::After(self.order[a + PLACES])
        } else {
            At::Before(self.order[a + 1])
        };
        self.phases
            .lease()
            .move_to(tile, at)
            .expect("a tile moves among its siblings");
    }
}

/// `core/reconcile_*`'s window and frames, and the reconcile bars'
/// (`tests/reconcile_bars.rs`).
///
/// A root whose Build reconciles `children` keyed children, each bound to
/// a `u64` of props its Paint reads. Key 0's child also reads a source of
/// its own in Paint and keeps one grandchild. A write stages a change and
/// [`Self::frame`] runs the window's frame: a [`Self::tick`] re-runs the
/// root with every child equal, a [`Self::bump`] makes one child's props
/// unequal, a [`Self::move_child`] reorders one child, and
/// [`Self::set_own`] reaches key 0's child without the root.
pub struct ReconcileLoad {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Siblings>,
    children: usize,
}

impl ReconcileLoad {
    /// The window, past its first frame.
    ///
    /// # Panics
    ///
    /// When `children` is 0.
    #[must_use]
    pub fn new(children: usize) -> Self {
        assert!(children > 0, "a reconcile load has a child");
        let config = Config {
            nodes: children + 8,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, SiblingList { st: None });
        let mut lease = phases.lease();
        let keys = 0..children as u64;
        let st = lease.insert_state(|cx| Siblings {
            order: cx.local(keys.clone().collect()),
            props: cx.local(keys.collect()),
            tick: cx.local(0),
            own: cx.local(0),
        });
        let root = lease.root();
        lease
            .body_mut::<SiblingList>(root)
            .expect("the list is the root")
            .st = Some(st);
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            children,
        };
        load.frame();
        load
    }

    /// Stage a re-run of the root that changes no child.
    pub fn tick(&mut self) {
        self.write(|siblings, marks| siblings.tick.edit(marks, |tick| *tick += 1));
    }

    /// Stage one more on `key`'s props.
    pub fn bump(&mut self, key: u64) {
        self.write(|siblings, marks| siblings.props.edit(marks, |props| props[key as usize] += 1));
    }

    /// Stage a move of the child at `from` to `to`, places in the order.
    pub fn move_child(&mut self, from: usize, to: usize) {
        self.write(|siblings, marks| {
            siblings.order.edit(marks, |order| {
                let key = order.remove(from);
                order.insert(to, key);
            });
        });
    }

    /// Stage `value` for key 0's own source.
    pub fn set_own(&mut self, value: u64) {
        self.write(|siblings, marks| {
            siblings.own.set(marks, value);
        });
    }

    fn write(&mut self, write: impl FnOnce(&mut Siblings, &mut Marks)) {
        let st = self.st;
        self.phases.lease().update(st, write);
    }

    /// Run the window's frame: what it visited.
    pub fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }

    /// `core/reconcile_equal`'s frame: a tick. Returns what it visited,
    /// folded.
    #[inline]
    pub fn frame_equal(&mut self) -> u64 {
        self.tick();
        fold(self.frame())
    }

    /// `core/reconcile_one`'s frame `k`: a bump of key `k` (mod the
    /// children). Returns what it visited, folded.
    #[inline]
    pub fn frame_one(&mut self, k: u64) -> u64 {
        self.bump(k % self.children as u64);
        fold(self.frame())
    }

    /// `core/reconcile_10k_move`'s frame `k`: the child 8 places after a
    /// spread place moved up to it, which the reconcile does in one move.
    /// Returns what it visited, folded.
    ///
    /// # Panics
    ///
    /// When the load has 8 children or fewer.
    #[inline]
    pub fn frame_move(&mut self, k: u64) -> u64 {
        const PLACES: usize = 8;
        assert!(self.children > PLACES, "a move load has the room");
        let a = (k as usize).wrapping_mul(7_919) % (self.children - PLACES);
        self.move_child(a + PLACES, a);
        fold(self.frame())
    }

    /// `core/reconcile_10k_move_down`'s frame `k`: the child at a spread
    /// place moved 8 places down, which the reconcile does in two moves,
    /// behind the unnamed children and then back. Returns what it visited,
    /// folded.
    ///
    /// # Panics
    ///
    /// When the load has 8 children or fewer.
    #[inline]
    pub fn frame_move_down(&mut self, k: u64) -> u64 {
        const PLACES: usize = 8;
        assert!(self.children > PLACES, "a move load has the room");
        let a = (k as usize).wrapping_mul(7_919) % (self.children - PLACES);
        self.move_child(a, a + PLACES);
        fold(self.frame())
    }

    /// Index builds so far.
    #[must_use]
    pub const fn index_builds(&self) -> u64 {
        self.phases.index_builds()
    }

    /// What `key`'s child's last Paint read, if it is mounted: a walk
    /// over the children, for tests.
    #[must_use]
    pub fn seen(&self, key: u64) -> Option<u64> {
        let root = self.phases.root();
        self.phases
            .nodes()
            .children(root)?
            .iter()
            .filter_map(|node| self.phases.body::<Sibling>(node))
            .find(|sibling| sibling.key == key)
            .map(|sibling| sibling.seen)
    }

    /// The children's keys, in table order, for tests.
    #[must_use]
    pub fn keys(&self) -> Vec<u64> {
        let root = self.phases.root();
        let children = self.phases.nodes().children(root);
        children
            .into_iter()
            .flatten()
            .filter_map(|node| self.phases.body::<Sibling>(node))
            .map(|sibling| sibling.key)
            .collect()
    }
}

/// A frame's visits in one word, for `black_box`.
fn fold(visits: Visits) -> u64 {
    visits.total() + (visits.compares() << 20) + (visits.skips() << 40)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, OnceLock};

    use kui_text::FontLibrary;

    use super::{
        BURST, CellStore, CellStoreEqual, EQUAL, GRID_COLUMNS, GRID_ROWS, GridLoad, HitLoad,
        LABELS, LayoutLoad, LayoutStep, NOTE_EVERY, PRICES, ReconcileLoad, RowsLoad, TICK_EVERY,
        TextLoad, TextStep,
    };
    use crate::phase::{MEASURE, PAINT, PLACE};

    fn fonts() -> Arc<FontLibrary> {
        static FONTS: OnceLock<Arc<FontLibrary>> = OnceLock::new();
        Arc::clone(FONTS.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
    }

    /// A tick frame, warm, runs the hundred price labels' Measure and
    /// Paint and nothing else, and shapes nothing: every price's shape is
    /// cached, and each label keeps its size (tabular digits), so the
    /// column does not run.
    #[test]
    fn a_text_tick_frame_measures_and_paints_the_prices_alone() {
        let mut load = TextLoad::new(TextStep::Tick, fonts());
        let height = load.frame(1);
        for k in 2..=PRICES {
            load.frame(k);
        }
        let prices = (LABELS / TICK_EVERY) as u64;
        let (shapes, evicted) = load.shapes();
        for k in 1..=6 {
            let before = load.phases().visits();
            assert_eq!(load.frame(k), height, "frame {k}: the note's height");
            let visits = load.phases().visits().since(before);
            assert_eq!(
                (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                (prices, 0, prices),
                "frame {k}: {visits:?}"
            );
        }
        assert_eq!(load.shapes(), (shapes, evicted), "warm: no shape");
        assert_eq!(evicted, 0);
    }

    /// A resize frame commits every label under the new width: the column
    /// and every label run Measure, the one-line labels hit, each note is
    /// shaped once at the new width, and the window's root (resized) and
    /// every label run Paint, the one-line labels at an unchanged size (the
    /// width latch). The note wraps at the widest width too.
    #[test]
    fn a_text_resize_frame_shapes_each_note_at_the_new_width() {
        let mut load = TextLoad::new(TextStep::Resize, fonts());
        let notes = (LABELS / NOTE_EVERY) as u64;
        for k in [1, 2, 3, 4, 1_023] {
            let (shapes, _) = load.shapes();
            let before = load.phases().visits();
            let note = load.frame(k);
            assert!(note > load.line(), "frame {k}: the note wraps");
            let visits = load.phases().visits().since(before);
            assert_eq!(visits.lane(MEASURE), 2 + LABELS as u64, "frame {k}");
            // The jump to the widest width re-breaks the notes, so the
            // column resizes and paints too.
            let column = u64::from(k == 1_023);
            assert_eq!(visits.lane(PAINT), 1 + column + LABELS as u64, "frame {k}");
            assert_eq!(load.shapes(), (shapes + notes, 0), "frame {k}");
        }
    }

    /// Over widths seen before, a resize frame runs the same Measures and
    /// Paints and shapes nothing.
    #[test]
    fn a_seen_resize_frame_shapes_nothing() {
        let mut load = TextLoad::new(TextStep::ResizeSeen, fonts());
        for k in 1..=8 {
            load.frame(k);
        }
        let shapes = load.shapes();
        for k in 9..=16 {
            let before = load.phases().visits();
            load.frame(k);
            let visits = load.phases().visits().since(before);
            assert_eq!(
                (visits.lane(MEASURE), visits.lane(PAINT)),
                (2 + LABELS as u64, 1 + LABELS as u64),
                "frame {k}"
            );
        }
        assert_eq!(load.shapes(), shapes, "every shape a hit");
    }

    /// The resize variant's shapes and evictions over the timing check's
    /// frames (60 unmeasured, 240 measured), per step, and then over ten
    /// times as many, for its row in `docs/perf/v2-ab-check.md`: run in
    /// release with `--ignored --nocapture`.
    #[test]
    #[ignore = "a report: 3,000 frames of shaping"]
    fn text_resize_shapes_and_evictions_per_step() {
        let mut load = TextLoad::new(TextStep::Resize, fonts());
        for k in 0..60 {
            load.frame(k);
        }
        let (shapes, evicted) = load.shapes();
        // Each measured frame's Paints: the root and every label, and the
        // column when a note's new lines resize it.
        let mut paints = std::collections::BTreeMap::<u64, u32>::new();
        for k in 60..300 {
            let before = load.phases().visits();
            load.frame(k);
            let paint = load.phases().visits().since(before).lane(PAINT);
            *paints.entry(paint).or_default() += 1;
        }
        let (now, gone) = load.shapes();
        println!(
            "per measured step: {:.2} shapes, {:.2} evictions; frames by Paints: {paints:?}",
            (now - shapes) as f64 / 240.0,
            (gone - evicted) as f64 / 240.0
        );
        let (shapes, evicted) = (now, gone);
        for k in 300..3_000 {
            load.frame(k);
        }
        let (now, gone) = load.shapes();
        let steps = 2_700.0;
        println!(
            "per step after: {:.2} shapes, {:.2} evictions",
            (now - shapes) as f64 / steps,
            (gone - evicted) as f64 / steps
        );
    }

    /// Each frame reads `k` from each of the three value cells, takes the
    /// three cells it wrote (ids 0, 1 and 2, made in that order) and drains
    /// the burst's ticks.
    #[test]
    fn cell_store_reads_what_it_wrote() {
        let mut load = CellStore::new();
        let ticks: u64 = (0..BURST).sum();
        let mut expected = 0_u64;
        for k in 1..=10 {
            // The ids 0, 1 and 2 sum to 3.
            expected += 3 * k + 3 + ticks;
            assert_eq!(load.frame(k), expected, "frame {k}");
        }
    }

    /// Each frame's stores are equal, so its drain takes no id, and it
    /// reads the three cells' `EQUAL`s plus `k`.
    #[test]
    fn cell_store_equal_takes_nothing() {
        let mut load = CellStoreEqual::new();
        let mut expected = 2 * EQUAL;
        for k in 1..=10 {
            expected += 3 * EQUAL + k;
            assert_eq!(load.frame(k), expected, "frame {k}");
        }
    }

    /// Each frame takes the ids of the cells it stored (`Latest` ids
    /// `0..half`, then `Shared` ids `half..cells`), and reads each of them
    /// twice from its row, `k` each time. The constructor's first reads
    /// cancel (`MAX ^ MAX`).
    #[test]
    fn rows_load_takes_and_reads_what_it_stored() {
        let (cells, stored) = (16, 3);
        let half = cells / 2;
        let mut load = RowsLoad::new(cells, stored);
        let mut expected = 0_u64;
        for k in 1..=10_u64 {
            let first = k as usize * stored;
            for n in 0..stored {
                let cell = ((first + n) % half) as u64;
                expected += cell + (half as u64 + cell) + 4 * k;
            }
            assert_eq!(load.frame(k), expected, "frame {k}");
        }
    }

    /// A leaf frame runs the bar, its row and the row's flex leaf, which
    /// takes what the bars leave (800 less 30 bars, one of them 20 or 27
    /// wide by turns), and places the row's 31 children.
    #[test]
    fn a_layout_leaf_frame_runs_the_bar_its_row_and_the_flex_leaf() {
        let mut load = LayoutLoad::new(LayoutStep::Leaf);
        for k in 1..=6 {
            let before = load.phases().visits();
            let width = load.frame(k);
            let visits = load.phases().visits().since(before);
            assert_eq!(
                width,
                if k.is_multiple_of(2) { 200 } else { 193 },
                "frame {k}"
            );
            assert_eq!(visits.lane(MEASURE), 3, "frame {k}: {visits:?}");
            assert_eq!(
                (
                    visits.layout_hits(),
                    visits.lane(PLACE),
                    visits.placements()
                ),
                (30, 3, 31),
                "frame {k}: {visits:?}"
            );
        }
    }

    /// A resize frame runs the window's root, the column, every row and
    /// every flex leaf, one device pixel wider each frame.
    #[test]
    fn a_layout_resize_frame_runs_every_row_and_flex_leaf() {
        let mut load = LayoutLoad::new(LayoutStep::Resize);
        for k in 1..=6 {
            let before = load.phases().visits();
            let width = load.frame(k);
            let visits = load.phases().visits().since(before);
            assert_eq!(width, 200 + k, "frame {k}");
            assert_eq!(visits.lane(MEASURE), 2 + 2 * 32, "frame {k}: {visits:?}");
        }
    }

    /// A grid frame asks each of its cells in dry mode; Measure runs the
    /// toggled bar in place, the grid, the window's root (the grid's width
    /// changed) and the first column's bars under its new width, 22 or 27,
    /// and the grid's other commits hit, as does the root's.
    #[test]
    fn a_grid_frame_asks_every_cell_and_commits_its_column() {
        let mut load = GridLoad::new();
        let cells = (GRID_COLUMNS * GRID_ROWS) as u64;
        let column = GRID_ROWS as u64;
        for k in 1..=6 {
            let before = load.phases().visits();
            let width = load.frame(k);
            let visits = load.phases().visits().since(before);
            assert_eq!(width, if k.is_multiple_of(2) { 22 } else { 27 });
            assert_eq!(
                (
                    visits.dry_runs(),
                    visits.lane(MEASURE),
                    visits.layout_hits(),
                    visits.placements()
                ),
                (cells, 3 + column, cells - column + 1, cells + 1),
                "frame {k}: {visits:?}"
            );
        }
    }

    /// Each frame's pointer lands on a tile, which hovers alone; a frame
    /// shows only when it mounted a tile.
    #[test]
    fn hit_loads_hover_a_tile_each_frame() {
        for (mut load, shows) in [
            (HitLoad::pointer_1k(), 0),
            (HitLoad::new(2_000, 1, false), 0),
            (HitLoad::new(2_000, 1, true), 1),
        ] {
            assert_eq!(load.phases.hit_indexes(), 1);
            for k in 1..=10 {
                assert_eq!(load.frame(k), 1 + shows, "frame {k}");
            }
        }
    }

    /// The move load moves a tile down and back: each frame hovers one
    /// tile, and the tiles are in their first order after each odd frame.
    #[test]
    fn the_move_load_moves_a_tile_down_and_back() {
        let mut load = HitLoad::hit_10k_move();
        let root = load.phases.root();
        for k in 0..6 {
            assert_eq!(load.frame(k), 1, "frame {k}");
            let order: Vec<_> = load.phases.nodes().children(root).unwrap().iter().collect();
            assert_eq!(order == load.order, k % 2 == 1, "frame {k}");
        }
    }

    /// An equal frame re-runs the root alone and compares every child,
    /// all equal; a bump re-runs the root and the one child's Paint, which
    /// sees the new props.
    #[test]
    fn reconcile_load_skips_equal_children() {
        let mut load = ReconcileLoad::new(64);
        for _ in 0..3 {
            load.tick();
            let step = load.frame();
            assert_eq!((step.total(), step.compares(), step.skips()), (1, 64, 64));
        }
        load.bump(5);
        let step = load.frame();
        assert_eq!((step.total(), step.compares(), step.skips()), (2, 64, 63));
        assert_eq!(load.seen(5), Some(6));
        assert_eq!(load.frame_equal(), 1 + (64 << 20) + (64 << 40));
        assert_eq!(load.frame_one(70), 2 + (64 << 20) + (63 << 40));
        assert_eq!(load.seen(6), Some(7));
    }

    /// A move reorders the children and keeps them; key 0's own source
    /// reaches it alone.
    #[test]
    fn reconcile_load_moves_and_owns() {
        let mut load = ReconcileLoad::new(8);
        load.move_child(6, 1);
        load.frame();
        assert_eq!(load.keys(), [0, 6, 1, 2, 3, 4, 5, 7]);
        let mut load = ReconcileLoad::new(10);
        load.frame_move(0);
        assert_eq!(load.keys(), [8, 0, 1, 2, 3, 4, 5, 6, 7, 9]);
        let mut load = ReconcileLoad::new(10);
        load.frame_move_down(0);
        assert_eq!(load.keys(), [1, 2, 3, 4, 5, 6, 7, 8, 0, 9]);
        load.set_own(40);
        let step = load.frame();
        assert_eq!((step.total(), step.compares()), (1, 0));
        assert_eq!(load.seen(0), Some(40));
    }
}
