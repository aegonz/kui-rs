//! The frames of `kui-render-bench ab`'s `core/` workloads. Not API.
//!
//! The timing check builds base's copy of the tool's workloads against
//! head's crates, so a workload that called the cells' constructors and
//! reads itself would stop building when a PR changes them. The workloads
//! call these loads instead: a PR that changes the cells, the phases,
//! layout or paint changes the bodies here, and the check measures it as
//! a product change.
//!
//! [`Desk`] is also the paint allocation floor's scene (kui-app's
//! `tests/floors.rs`), and [`PaintLoad`]'s tick is its allocation row
//! (`kui-render-bench`'s `core_alloc` bench).

use std::sync::Arc;
use std::time::Instant;

use kui_locale::{Currency, Figure, Fixed, Fmt, Locale};
use kui_records::{
    DeltaCapacity, FrameDelta, KindId, Paint as Fill, PaletteEntry, RowKind, RowLocal,
};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextShaping, TextStyle};
use kui_types::Color;
use kui_types::catalog::CatalogId;
use kui_types::icon::{IconId, IconWeight};

use crate::anim::{Activity, Curve, LoopSpec, LoopWave, PerceptualQuantum};
use crate::cells::{Changes, Latest, LatestTx, Local, Rows, Shared, SharedTx};
use crate::inbox::{Budget, Inbox, InboxTx, Never};
use crate::input::{
    Button, Event, Handled, Input, Key, KeyCode, Modifiers, NamedKey, Pass, Pending, Point,
    ScopeStep, Stamp, Text,
};
use crate::layout::{
    Align2, BoxProps, Constraints, Cross as LayoutCross, Flex, Grid, ParentData, Size, SizedBox,
    Track,
};
use crate::node::{
    LaneBits, MountSpec, NodeError, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec,
};
use crate::numeric::{Num, NumBuf};
use crate::paint::{PaintStats, SlotStats};
use crate::phase::{
    BUILD, Body, BuildCx, Config, EventCx, Lease, MEASURE, Marks, MeasureCx, Memo, PLACE, PROPS,
    PaintCx, Phases, PlaceCx, PropsCx, Rd, StateId, TextConfig, WakeStats, lane,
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
        let (inbox, inbox_tx) = Inbox::new(&changes, 256, Never);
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

/// `core/layout_*_1k`'s rows: a `Flex` column of this many rows.
const ROWS: usize = 32;
/// `core/layout_resize_100k`'s rows: 3,125 × (1 row + 31 children) + 2 = 100,002 nodes
/// (4.8 MB `Entry` column, past L2 cache per ADR-056 §3.5).
const ROWS_100K: usize = 3_125;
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
    /// `core/layout_resize_100k`: the same viewport resize across 100,002 nodes
    /// (3,125 rows of 31 children; 4.8 MB `Entry` column past L2 cache).
    Resize100k,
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
        let rows = match step {
            LayoutStep::Leaf | LayoutStep::Resize => ROWS,
            LayoutStep::Resize100k => ROWS_100K,
        };
        let config = Config {
            nodes: 1 + 1 + rows * (1 + BARS),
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
            for row in 0..rows {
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
            LayoutStep::Resize | LayoutStep::Resize100k => {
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

/// `core/layout_boxed_1k`'s leaves: 1,000 boxed leaves in one column.
pub const BOXED_LEAVES: usize = 1_000;

crate::state! {
    /// [`BoxedLoad`]'s leaf height, varied per frame so all 1,000 leaves
    /// re-measure under their fixed box width.
    struct BoxedHeight {
        height: Local<f32>,
    }
}

/// One of `core/layout_boxed_1k`'s leaves: wants `(80.0, height)` within its
/// constraints (its width is fixed to `120.0` by either `BoxProps` or a
/// `SizedBox` wrapper).
struct BoxedBar {
    st: StateId<BoxedHeight>,
}

impl Body for BoxedBar {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let height = *rd.local(&rd.state(self.st).height);
        cx.constraints().constrain(Size::new(80.0, height))
    }
}

/// `core/layout_boxed_1k`'s window and frame (ADR-056 §3.6).
///
/// A window of 1,002 nodes (`BoxedLoad::new()`, using node-level
/// [`BoxProps::width`]) or 2,002 nodes (`BoxedLoad::wrapped()`, using a
/// [`SizedBox`] wrapper per leaf): root, a `Flex` column (`Cross::Start`), and
/// 1,000 leaves each fixed to 120 pt wide whose height ticks per frame
/// (`12..16` pt). Each frame marks every leaf's Measure, running 1,000
/// `boxed_inner` clamps and 1,001 Measure visits (`BoxProps`) vs 2,001 Measure
/// visits and 1,001 Place visits (`SizedBox` wrappers), with identical leaf
/// rects and zero allocations once warm.
pub struct BoxedLoad {
    phases: Phases,
    delta: FrameDelta,
    height: StateId<BoxedHeight>,
    first: NodeId,
    last: NodeId,
}

impl BoxedLoad {
    /// The `BoxProps` window (`core/layout_boxed_1k`), after its first frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn new() -> Self {
        Self::build(false)
    }

    /// The control window using 1,000 [`SizedBox`] wrappers around the same
    /// 1,000 leaves, after its first frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn wrapped() -> Self {
        Self::build(true)
    }

    fn build(wrapped: bool) -> Self {
        let nodes = 2 + if wrapped {
            2 * BOXED_LEAVES
        } else {
            BOXED_LEAVES
        };
        let config = Config {
            nodes,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 20_000, 1.0);
        let spec = MountSpec::new(NodeKind::new(1));
        let (height, first, last) = {
            let mut lease = phases.lease();
            let height = lease.insert_state(|cx| BoxedHeight {
                height: cx.local(12.0),
            });
            let root = lease.root();
            let column = lease
                .mount(
                    Some(root),
                    At::End,
                    spec,
                    Flex::column().cross(LayoutCross::Start),
                )
                .expect("column");
            let mut first = None;
            let mut last = None;
            for _ in 0..BOXED_LEAVES {
                let leaf = if wrapped {
                    let sized = lease
                        .mount(Some(column), At::End, spec, SizedBox::width(120.0))
                        .expect("sized box");
                    lease
                        .mount(Some(sized), At::End, spec, BoxedBar { st: height })
                        .expect("leaf")
                } else {
                    let leaf = lease
                        .mount(Some(column), At::End, spec, BoxedBar { st: height })
                        .expect("leaf");
                    lease
                        .set_box_props(leaf, BoxProps::width(120.0))
                        .expect("box");
                    leaf
                };
                first.get_or_insert(leaf);
                last = Some(leaf);
            }
            (height, first.expect("first"), last.expect("last"))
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
            height,
            first,
            last,
        };
        load.frame(0);
        load
    }

    /// Frame `k`; returns the last leaf's bottom edge in points.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let h = 12.0 + (k % 4) as f32;
        self.phases
            .lease()
            .update(self.height, |state, marks| state.height.set(marks, h));
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases
            .abs_rect(self.last)
            .map_or(0, |rect| (rect[1] + rect[3]) as u64)
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The first leaf's id (tests).
    #[must_use]
    pub const fn first(&self) -> NodeId {
        self.first
    }

    /// The last leaf's id (tests).
    #[must_use]
    pub const fn last(&self) -> NodeId {
        self.last
    }
}

impl Default for BoxedLoad {
    fn default() -> Self {
        Self::new()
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
/// [`TextLoad::resize_cut_jump`]'s step, in device pixels a frame (modulo
/// 1,024): odd, so 1,024 frames visit every width once, and far wider than
/// a grapheme, so no frame lands near the last.
const RESIZE_JUMP: u64 = 397;
/// What [`TextLoad::tofu_resize`]'s notes hold after [`NOTE`]: U+27F3,
/// which only Apple Symbols has (in the curated library, the walk's last
/// stage), and U+0378, which no face has (unassigned), each its own word,
/// so each note's shape walks the fallback faces twice.
const TOFU: &str = " \u{27F3} \u{0378}";

/// The resize's viewport width at frame `k` for a step of `stride` device
/// pixels a frame: 800 plus `k * stride` modulo 1,024, so 800 to 1,823.
const fn resize_width(stride: u64, k: u64) -> u32 {
    800 + ((k % 1_024) * stride % 1_024) as u32
}
/// A note's text after its number: wider than the widest viewport the
/// resize variant reaches, so every note wraps at every step. It keeps the
/// byte length of each word of the text the rows were first measured with,
/// and each word that can end a line ends within a tenth of a pixel of
/// where that text's did, so the lines break where they did at all but a
/// few widths. A new text moves the `core/layout_text_resize_*` rows.
const NOTE: &str = "Bands arrive in crowds at the hall, and the room thins out by \
    midday: the clamor shifts, the noise on each side falls away, and a \
    history piece that sat comfortably inside the arena now finds itself \
    alone at the top of the media. The matrix keeps every print on its own \
    row, so a pitch that moves a step moves one label and nothing else, \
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
    /// A numbered note that wraps, holding [`TOFU`].
    TofuNote,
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
            Shows::TofuNote => cx.text_args(format_args!("Note {index}: {NOTE}{TOFU}"), style),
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

/// How a [`TextLoad`]'s notes are set.
#[derive(Debug, Clone, Copy)]
enum Notes {
    /// Wrapped at the column's width.
    Wrap,
    /// On one line, cut with an ellipsis at each width.
    Cut,
    /// Wrapped, each holding [`TOFU`], shaped with the given shaping.
    Tofu(TextShaping),
    /// Wrapped, each asking a bold weight.
    Bold,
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
/// frame alone. [`TextLoad::resize_cut`] is the resize with each note on
/// one line (the default overflow), wider than every width, so each new
/// width cuts it again with an ellipsis instead of wrapping it, and
/// [`TextLoad::resize_cut_jump`] is that cut resize stepping 397 device
/// pixels a frame instead of one. [`TextLoad::tofu_resize`] and
/// [`TextLoad::tofu_basic_resize`] are the resize with each note holding
/// `TOFU` (a wrapped note's symbol and unassigned code point), over a
/// library with host fonts, under each shaping: what a
/// wrapping label holding a character the fonts lack costs a live resize
/// (F-741). [`TextLoad::resize_bold`] is the resize with its notes asking
/// a bold weight the family does not have, so each note's glyphs are keyed
/// at the weight the face draws. Then the frame runs Build to Props. A label draws its
/// text, so it declares a segment, as a program's label does; the column
/// draws nothing and declares none, so it never paints.
pub struct TextLoad {
    phases: Phases,
    delta: FrameDelta,
    step: TextStep,
    /// [`TextStep::Resize`]'s step, in device pixels a frame: 1, or
    /// [`RESIZE_JUMP`] for [`Self::resize_cut_jump`].
    stride: u64,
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
        Self::with_notes(step, fonts, Notes::Wrap, 1)
    }

    /// `core/layout_text_resize_cut_1k`'s window: [`TextStep::Resize`]'s,
    /// its notes on one line, after its first frame. What a resize costs a
    /// label that overflows. A constructor, not a step, so the timing
    /// check's workloads from a base without it build against this module.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn resize_cut(fonts: Arc<FontLibrary>) -> Self {
        Self::with_notes(TextStep::Resize, fonts, Notes::Cut, 1)
    }

    /// `core/layout_text_resize_cut_1k`'s window stepping 397 device pixels
    /// a frame (modulo 1,024) instead of one, after its first frame: the
    /// timing check's `core/layout_text_resize_cut_jump_1k`. Each frame
    /// lands on a width not seen before (397 is odd, so all 1,024 widths
    /// come round before one repeats), far from the last, so each frame
    /// cuts every note again: what a cut costs when it misses. It misses
    /// because a node is served only its last shape, 397 or 627 pixels
    /// away, and the cache's lookup takes the exact width; widths 49
    /// frames apart are 3 pixels apart (49 × 397 is 1,021 modulo 1,024),
    /// so a lookup that served a cut held at a nearby width would hit
    /// here. A constructor, like [`Self::resize_cut`].
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn resize_cut_jump(fonts: Arc<FontLibrary>) -> Self {
        Self::with_notes(TextStep::Resize, fonts, Notes::Cut, RESIZE_JUMP)
    }

    /// `core/layout_text_tofu_resize_1k`'s window (F-741):
    /// [`TextStep::Resize`]'s, each note holding [`TOFU`], after its first
    /// frame. Each new width shapes each note again, and each shape walks
    /// the fallback faces for U+27F3 and again for U+0378: what a wrapping
    /// label holding a character the fonts lack costs a live resize under
    /// Advanced shaping. `fonts` should hold host fonts
    /// (`kui_text::testing::plex_sans_over_host`), or there is nothing to
    /// walk. A constructor, like [`Self::resize_cut`].
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn tofu_resize(fonts: Arc<FontLibrary>) -> Self {
        Self::with_notes(
            TextStep::Resize,
            fonts,
            Notes::Tofu(TextShaping::Advanced),
            1,
        )
    }

    /// `core/layout_text_tofu_basic_resize_1k`'s window (F-741):
    /// [`Self::tofu_resize`]'s, its notes shaped with Basic shaping.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn tofu_basic_resize(fonts: Arc<FontLibrary>) -> Self {
        Self::with_notes(TextStep::Resize, fonts, Notes::Tofu(TextShaping::Basic), 1)
    }

    /// `core/layout_text_resize_bold_1k`'s window: [`TextStep::Resize`]'s,
    /// its notes bold, after its first frame. In a family with no bold face
    /// (the timing check's IBM Plex Sans is its Regular alone) a bold note
    /// draws the nearest face, at that face's own weight, and the text
    /// engine keys each of its glyphs at the weight drawn, not the one
    /// asked: what a resize costs a label whose face draws another weight
    /// than it asks. A constructor, like [`Self::resize_cut`].
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn resize_bold(fonts: Arc<FontLibrary>) -> Self {
        Self::with_notes(TextStep::Resize, fonts, Notes::Bold, 1)
    }

    /// The window, its notes set as `notes` says, resizing `stride` device
    /// pixels a frame.
    fn with_notes(step: TextStep, fonts: Arc<FontLibrary>, notes: Notes, stride: u64) -> Self {
        let mut styles = DeclaredStyles::new();
        let base = TextStyle::default().font_size(13.0);
        let (line, wrap) = (styles.declare(&base.max_lines(1)), styles.declare(&base));
        let (note_shows, note_style) = match notes {
            Notes::Wrap => (Shows::Note, wrap),
            Notes::Cut => (Shows::Note, line),
            Notes::Tofu(TextShaping::Advanced) => (Shows::TofuNote, wrap),
            Notes::Tofu(shaping) => (Shows::TofuNote, styles.declare(&base.shaping(shaping))),
            Notes::Bold => (Shows::Note, styles.declare(&base.bold())),
        };
        let config = Config {
            nodes: 2 + LABELS,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 1.0);
        let spec = MountSpec::new(NodeKind::new(1));
        let label_spec = spec.segment(SegmentSpec::default());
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
                    (note_shows, note_style)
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
                    .mount(Some(column), At::End, label_spec, label)
                    .expect("a mount");
                match shows {
                    Shows::Note | Shows::TofuNote => note.get_or_insert(label),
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
            stride,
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
                let width = resize_width(self.stride, k);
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
        (engine.shape_invocations(), engine.evictions())
    }
}

/// `core/layout_text_decorated_1k`'s underlined names: every tenth label
/// from the third (100 labels, none a price's or a note's).
const UNDERLINED_AT: usize = 3;

/// What a [`DecoratedLabel`] shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decorated {
    /// Its price, struck through: the tick's cents plus its index, read in
    /// Measure and Paint.
    Price,
    /// Its name, with descenders, underlined: the tick read in Paint
    /// alone, so it paints again each frame at the same size and text.
    Display,
}

/// One of `core/layout_text_decorated_1k`'s decorated labels: it measures
/// its text, as a [`TextLabel`] does, and draws it.
struct DecoratedLabel {
    index: u32,
    style: StyleId,
    shows: Decorated,
    tick: StateId<Tick>,
}

impl Body for DecoratedLabel {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (index, style) = (self.index, self.style);
        let size = match self.shows {
            Decorated::Price => {
                let cents = *rd.local(&rd.state(self.tick).cents) + u64::from(index);
                cx.text_args(format_args!("{}.{:02}", cents / 100, cents % 100), style)
            }
            Decorated::Display => cx.text_args(format_args!("Display {index}"), style),
        };
        size.size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let (index, style, paint) = (self.index, self.style, Fill::slot(1));
        let cents = *rd.local(&rd.state(self.tick).cents);
        match self.shows {
            Decorated::Price => {
                let cents = cents + u64::from(index);
                cx.text(
                    [0.0, 0.0],
                    format_args!("{}.{:02}", cents / 100, cents % 100),
                    style,
                    Align2::LEFT_TOP,
                    paint,
                );
            }
            Decorated::Display => cx.text(
                [0.0, 0.0],
                format_args!("Display {index}"),
                style,
                Align2::LEFT_TOP,
                paint,
            ),
        }
    }
}

/// What a [`DecoratedTextLoad`] frame published (tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoratedFrame {
    /// Segments written.
    pub segments: u64,
    /// Their runs.
    pub runs: u64,
    /// Their line records.
    pub lines: u64,
}

/// `core/layout_text_decorated_1k`'s window and frame (1.13b).
///
/// [`TextLoad`]'s tick window, its hundred prices struck through and a
/// hundred of its names underlined ("Display" and their number: `p` and
/// `y` reach below the underline, so each has cuts), and those 200 labels
/// draw their text. Each frame the prices tick a cent, as
/// [`TextStep::Tick`]'s do, and the names paint again at the same text:
/// the struck prices run Measure and Paint and are written, each a glyph
/// run and one line record; the names run Paint, draw their underline
/// pieces as their shape keeps them and their glyphs, and equal what
/// is stored, so nothing of theirs is written. Warm, every shape is a
/// cache hit and no cut is made. The other 800 labels draw nothing, as in
/// [`TextLoad`].
pub struct DecoratedTextLoad {
    phases: Phases,
    delta: FrameDelta,
    tick: StateId<Tick>,
    /// The 200 decorated labels, prices and names by turns.
    decorated: Vec<NodeId>,
}

impl DecoratedTextLoad {
    /// The window, with text in `fonts`, after its first FULL frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>) -> Self {
        Self::with_lines(fonts, true)
    }

    /// `core/layout_text_paint_1k`'s window (F-738): the same window with
    /// its 200 labels' styles undecorated, so they paint plain shaped text,
    /// the path every label's repaint takes: the same labels, their glyphs
    /// alone.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn plain(fonts: Arc<FontLibrary>) -> Self {
        Self::with_lines(fonts, false)
    }

    fn with_lines(fonts: Arc<FontLibrary>, lines: bool) -> Self {
        let mut styles = DeclaredStyles::new();
        let base = TextStyle::default().font_size(13.0);
        let line = styles.declare(&base.max_lines(1));
        let wrap = styles.declare(&base);
        let (struck, underlined) = if lines {
            (
                styles.declare(&base.max_lines(1).strikethrough()),
                styles.declare(&base.max_lines(1).underline()),
            )
        } else {
            (line, line)
        };
        let config = Config {
            nodes: 2 + LABELS,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 1.0);
        let spec = MountSpec::new(NodeKind::new(1));
        let label_spec = spec.segment(SegmentSpec::default());
        // A price draws six glyphs and its strike; a name eleven glyphs
        // and its underline in up to four pieces.
        let price_spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(8).records(KindId::Line, 1),
            ..label_spec
        };
        let display_spec = MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Line, 4).glyph_run(12),
            ..label_spec
        };
        let (tick, decorated) = {
            let mut lease = phases.lease();
            let tick = lease.insert_state(|cx| Tick {
                cents: cx.local(10_000),
            });
            let root = lease.root();
            let column = lease
                .mount(Some(root), At::End, spec, Flex::column())
                .expect("a mount");
            let mut decorated = Vec::with_capacity(2 * LABELS / TICK_EVERY);
            for index in 0..LABELS {
                let shows = if index.is_multiple_of(TICK_EVERY) {
                    Some((Decorated::Price, struck, price_spec))
                } else if index % TICK_EVERY == UNDERLINED_AT {
                    Some((Decorated::Display, underlined, display_spec))
                } else {
                    None
                };
                let label = match shows {
                    Some((shows, style, spec)) => {
                        let label = DecoratedLabel {
                            index: index as u32,
                            style,
                            shows,
                            tick,
                        };
                        decorated.push(
                            lease
                                .mount(Some(column), At::End, spec, label)
                                .expect("a mount"),
                        );
                        continue;
                    }
                    None if index % NOTE_EVERY == NOTE_AT => TextLabel {
                        index: index as u32,
                        style: wrap,
                        shows: Shows::Note,
                    },
                    None => TextLabel {
                        index: index as u32,
                        style: line,
                        shows: Shows::Name,
                    },
                };
                lease
                    .mount(Some(column), At::End, label_spec, label)
                    .expect("a mount");
            }
            (tick, decorated)
        };
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 256 << 10,
            segments: 512,
            runs: 1_024,
            edits: 64,
            ids: 512,
        });
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            tick,
            decorated,
        }
    }

    /// Tick the prices to frame `k`'s cent and run the frame.
    #[inline]
    fn step(&mut self, k: u64) -> bool {
        self.step_to(10_000 + k % PRICES)
    }

    /// Tick the prices to `cents` and run the frame.
    #[inline]
    fn step_to(&mut self, cents: u64) -> bool {
        self.phases
            .lease()
            .update(self.tick, |state, marks| state.cents.set(marks, cents));
        self.phases.frame(false, &mut self.delta).shown
    }

    /// Frame `k`; returns the segments it wrote, plus one when it showed
    /// something.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let shown = self.step(k);
        let written = self.delta.segments().len() as u64 + u64::from(shown);
        self.delta.reset();
        written
    }

    /// Frame `k` with prices no frame showed before (from 200.00 up a
    /// cent a frame), so each is shaped and allocates: the allocation
    /// floor's planted failure (tests).
    pub fn frame_unseen(&mut self, k: u64) -> u64 {
        let shown = self.step_to(20_000 + k);
        let written = self.delta.segments().len() as u64 + u64::from(shown);
        self.delta.reset();
        written
    }

    /// Frame `k`, and what it published (tests).
    pub fn frame_counted(&mut self, k: u64) -> DecoratedFrame {
        self.step(k);
        let runs = self.delta.runs();
        let frame = DecoratedFrame {
            segments: self.delta.segments().len() as u64,
            runs: runs.len() as u64,
            lines: (runs.iter())
                .filter(|run| run.kind == KindId::Line)
                .map(|run| u64::from(run.count))
                .sum(),
        };
        self.delta.reset();
        frame
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The first underlined name (tests).
    #[must_use]
    pub fn display(&self) -> NodeId {
        self.decorated[1]
    }

    /// The line records the decorated labels hold: what a frame that
    /// paints them all records (tests).
    ///
    /// # Panics
    ///
    /// Never: each decorated label paints.
    #[must_use]
    pub fn recorded_lines(&self) -> u64 {
        (self.decorated.iter())
            .map(|&label| {
                let stored = self.phases.stored_segment(label).expect("a painting node");
                (stored.records.iter())
                    .filter(|(kind, _)| *kind == KindId::Line)
                    .count() as u64
            })
            .sum()
    }

    /// The shapes the window's engine has made, its evictions, and the
    /// underline cut lists it has made (tests).
    ///
    /// # Panics
    ///
    /// Never: the window has text.
    pub fn shapes(&mut self) -> (u64, u64, u64) {
        let engine = self.phases.text_mut().expect("a window with text");
        (
            engine.shape_invocations(),
            engine.evictions(),
            engine.cut_passes(),
        )
    }
}

/// One of `core/numeric_decorated_*`'s amounts: a figure past a thousand
/// drawn from its numeric table (`try_emit_numeric::<true>`), the tick's
/// cents plus its index, read in Measure and Paint. A settled amount is
/// struck through ("1,1NN.NN"); an owed one is underlined and in brackets
/// ("(1,1NN.NN)"), so the brackets and the comma cut its underline.
struct AmountLabel {
    index: u32,
    style: StyleId,
    owed: bool,
    tick: StateId<Tick>,
}

impl AmountLabel {
    /// The amount at `cents` (the tick's): its thousands, units and cents.
    fn amount(&self, cents: u64) -> (u64, u64, u64) {
        let cents = 100_000 + cents + u64::from(self.index);
        (cents / 100_000, cents / 100 % 1_000, cents % 100)
    }
}

impl Body for AmountLabel {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (thousands, units, cents) = self.amount(*rd.local(&rd.state(self.tick).cents));
        let size = if self.owed {
            cx.text_args(
                format_args!("({thousands},{units:03}.{cents:02})"),
                self.style,
            )
        } else {
            cx.text_args(
                format_args!("{thousands},{units:03}.{cents:02}"),
                self.style,
            )
        };
        size.size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let (thousands, units, cents) = self.amount(*rd.local(&rd.state(self.tick).cents));
        let (at, style, align, paint) = ([0.0, 0.0], self.style, Align2::LEFT_TOP, Fill::slot(1));
        if self.owed {
            cx.text(
                at,
                format_args!("({thousands},{units:03}.{cents:02})"),
                style,
                align,
                paint,
            );
        } else {
            cx.text(
                at,
                format_args!("{thousands},{units:03}.{cents:02}"),
                style,
                align,
                paint,
            );
        }
    }
}

/// `core/numeric_decorated_1k`'s and `core/numeric_decorated_2x_1k`'s
/// window and frame (F-689).
///
/// [`TextLoad`]'s tick window at scale 1 or 2, its hundred prices made
/// amounts past a thousand drawn from their numeric table, fifty settled
/// (struck through) and fifty owed (underlined, in brackets: the brackets
/// and the comma cut the underline) by turns. Each frame the amounts tick a cent,
/// as [`TextStep::Tick`]'s prices do: each runs Measure and Paint from
/// the table, with no shape, and is written, its glyph run and its line
/// records (a strike, or the underline's pieces). Warm, every underline's
/// extents are held with its style. The other 900 labels draw nothing,
/// as in [`TextLoad`].
pub struct NumericDecoratedLoad {
    phases: Phases,
    delta: FrameDelta,
    tick: StateId<Tick>,
    /// The 100 amounts, settled and owed by turns.
    amounts: Vec<NodeId>,
}

impl NumericDecoratedLoad {
    /// The window at `scale`, with text in `fonts`, after its amounts'
    /// table landed and its first FULL frame.
    ///
    /// # Panics
    ///
    /// When the amounts' table does not land within
    /// `CHAIN_TABLE_TICKS` waits; never otherwise: the table holds its
    /// nodes.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>, scale: f32) -> Self {
        let mut styles = DeclaredStyles::new();
        let base = TextStyle::default().font_size(13.0);
        let line = styles.declare(&base.max_lines(1));
        let wrap = styles.declare(&base);
        let figure = base.max_lines(1).shaping(kui_text::TextShaping::Numeric);
        let settled = styles.declare(&figure.strikethrough());
        let owed = styles.declare(&figure.underline());
        let config = Config {
            nodes: 2 + LABELS,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, scale);
        // The table lands before the first frame, so every frame draws the
        // amounts from it (as `ChainTickLoad` waits for its own).
        {
            let engine = phases.text_mut().expect("window has text");
            let mut ticks = 0_u32;
            while engine.numeric(settled).is_none() || engine.numeric(owed).is_none() {
                engine.drain_numeric();
                ticks += 1;
                assert!(
                    ticks < CHAIN_TABLE_TICKS,
                    "numeric table did not land for NumericDecoratedLoad"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let spec = MountSpec::new(NodeKind::new(1));
        let label_spec = spec.segment(SegmentSpec::default());
        // A settled amount draws eight glyphs and its strike; an owed one
        // ten glyphs and its underline in up to four pieces.
        let settled_spec = MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Line, 1).glyph_run(8),
            ..label_spec
        };
        let owed_spec = MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Line, 4).glyph_run(10),
            ..label_spec
        };
        let (tick, amounts) = {
            let mut lease = phases.lease();
            let tick = lease.insert_state(|cx| Tick {
                cents: cx.local(10_000),
            });
            let root = lease.root();
            let column = lease
                .mount(Some(root), At::End, spec, Flex::column())
                .expect("a mount");
            let mut amounts = Vec::with_capacity(LABELS / TICK_EVERY);
            for index in 0..LABELS {
                if index.is_multiple_of(TICK_EVERY) {
                    let owed_turn = !(index / TICK_EVERY).is_multiple_of(2);
                    let (style, spec) = if owed_turn {
                        (owed, owed_spec)
                    } else {
                        (settled, settled_spec)
                    };
                    let label = AmountLabel {
                        index: index as u32,
                        style,
                        owed: owed_turn,
                        tick,
                    };
                    amounts.push(
                        lease
                            .mount(Some(column), At::End, spec, label)
                            .expect("a mount"),
                    );
                    continue;
                }
                let label = if index % NOTE_EVERY == NOTE_AT {
                    TextLabel {
                        index: index as u32,
                        style: wrap,
                        shows: Shows::Note,
                    }
                } else {
                    TextLabel {
                        index: index as u32,
                        style: line,
                        shows: Shows::Name,
                    }
                };
                lease
                    .mount(Some(column), At::End, label_spec, label)
                    .expect("a mount");
            }
            (tick, amounts)
        };
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 256 << 10,
            segments: 512,
            runs: 1_024,
            edits: 64,
            ids: 512,
        });
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            tick,
            amounts,
        }
    }

    /// Tick the amounts to `cents` and run the frame.
    #[inline]
    fn step_to(&mut self, cents: u64) -> bool {
        self.phases
            .lease()
            .update(self.tick, |state, marks| state.cents.set(marks, cents));
        self.phases.frame(false, &mut self.delta).shown
    }

    /// Frame `k` (the amounts at its cent, through [`PRICES`] of them);
    /// returns the segments it wrote, plus one when it showed something.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let shown = self.step_to(10_000 + k % PRICES);
        let written = self.delta.segments().len() as u64 + u64::from(shown);
        self.delta.reset();
        written
    }

    /// Frame `k` at amounts no frame showed before (from 200.00 up a cent
    /// a frame): drawn from the table, they shape nothing (tests).
    pub fn frame_unseen(&mut self, k: u64) -> u64 {
        let shown = self.step_to(20_000 + k);
        let written = self.delta.segments().len() as u64 + u64::from(shown);
        self.delta.reset();
        written
    }

    /// Frame `k`, and what it published (tests).
    pub fn frame_counted(&mut self, k: u64) -> DecoratedFrame {
        self.step_to(10_000 + k % PRICES);
        let runs = self.delta.runs();
        let frame = DecoratedFrame {
            segments: self.delta.segments().len() as u64,
            runs: runs.len() as u64,
            lines: (runs.iter())
                .filter(|run| run.kind == KindId::Line)
                .map(|run| u64::from(run.count))
                .sum(),
        };
        self.delta.reset();
        frame
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The first settled amount and the first owed one (tests).
    #[must_use]
    pub fn amounts(&self) -> [NodeId; 2] {
        [self.amounts[0], self.amounts[1]]
    }

    /// The shapes the window's engine has made (tests).
    ///
    /// # Panics
    ///
    /// Never: the window has text.
    pub fn shapes(&mut self) -> u64 {
        let engine = self.phases.text_mut().expect("a window with text");
        engine.shape_invocations()
    }
}

/// [`IconLoad`]'s icons.
const ICONS: usize = 1_000;

/// One of [`IconLoad`]'s icons, drawn in one of two inks by turns.
struct IconLabel {
    id: IconId,
    px: f32,
    tick: StateId<Tick>,
}

impl Body for IconLabel {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(24.0, 24.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let ink = Fill::slot(1 + (*rd.local(&rd.state(self.tick).cents) % 2) as u16);
        let Size { width, height } = cx.size();
        let drawn = cx.icon(
            [0.0, 0.0, width, height],
            self.id,
            IconWeight::Regular,
            self.px,
            ink,
        );
        debug_assert!(drawn, "the load's fonts hold its icons");
    }
}

/// `core/icons_1k`'s window and frame: a thousand icons at 2x.
///
/// Each icon is its own segment, in five sizes by turns. Each frame changes
/// every icon's ink: each runs Paint and is written, one glyph. What an
/// icon's Paint costs a frame that draws it again.
pub struct IconLoad {
    phases: Phases,
    delta: FrameDelta,
    tick: StateId<Tick>,
}

impl IconLoad {
    /// The window, drawing the first three icons of set `set`, which
    /// `fonts` holds, after its first FULL frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>, set: CatalogId) -> Self {
        let config = Config {
            nodes: 2 + ICONS,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, DeclaredStyles::new()));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 2.0);
        let spec = MountSpec::new(NodeKind::new(1));
        let icon_spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(1),
            ..spec.segment(SegmentSpec::default())
        };
        let mut lease = phases.lease();
        let tick = lease.insert_state(|cx| Tick { cents: cx.local(0) });
        let root = lease.root();
        let column = lease
            .mount(Some(root), At::End, spec, Flex::column())
            .expect("a mount");
        for at in 0..ICONS {
            let index = (at % 3) as u16;
            let label = IconLabel {
                id: IconId { set, index },
                px: [12.0, 14.0, 16.0, 20.0, 24.0][at % 5],
                tick,
            };
            let mounted = lease.mount(Some(column), At::End, icon_spec, label);
            mounted.expect("a mount");
        }
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 256 << 10,
            segments: 1_024,
            runs: 1_024,
            edits: 64,
            ids: 1_024,
        });
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            tick,
        }
    }

    /// Frame `k`, every icon in its other ink; returns the segments it
    /// wrote.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        self.phases
            .lease()
            .update(self.tick, |state, marks| state.cents.set(marks, k));
        self.phases.frame(false, &mut self.delta);
        let written = self.delta.segments().len() as u64;
        self.delta.reset();
        written
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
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

/// A sibling's spec: [`crate::phase::Kids::child`]'s plain node, with a
/// segment. Its Paint reads its props, and Paint runs only on a node with
/// a segment.
const SIBLING: MountSpec = MountSpec::new(NodeKind::new(0)).segment(SegmentSpec {
    overlay: false,
    root: false,
});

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
        let _ = rd.local(&siblings.tick);
        let props = rd.local(&siblings.props);
        let order = rd.local(&siblings.order);
        cx.children(|kids| {
            for &key in order {
                kids.child_with(key, SIBLING, props[key as usize], || Sibling::new(st, key))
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
                kids.child_with(0, SIBLING, 0_u64, || Sibling::new(st, u64::MAX))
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

/// Charts on the [`Desk`].
pub const CHARTS: u32 = 6;
/// Chunk segments a chart holds.
pub const CHUNKS: u32 = 16;
/// Bars a chunk draws.
pub const CHUNK_BARS: u32 = 32;
/// A bar's width and a chart's height, in points.
const BAR: f32 = 1.0;
const CHART_H: f32 = 300.0;
/// The tick after which the grid and the strip grow: the allocation
/// floor's warm-up (kui-app's `ALLOC_WARM_UP`).
const GROW_FROM: u64 = 16;
/// The most lines the grid draws: its reserve.
pub const GRID_LINES: u32 = 9;
/// The most quads the strip draws: its reserve.
pub const STRIP_QUADS: u32 = 43;

/// The grid's lines at tick `t`: 5, then one more every 24 ticks after
/// tick 16 (the floor's warm-up), up to [`GRID_LINES`] at tick 112.
#[must_use]
pub fn grid_lines(t: u64) -> u32 {
    let grown = t.saturating_sub(GROW_FROM) / 24;
    GRID_LINES.min(5 + u32::try_from(grown).unwrap_or(u32::MAX))
}

/// The strip's quads at tick `t`: 42, and [`STRIP_QUADS`] from tick 76.
#[must_use]
pub fn strip_quads(t: u64) -> u32 {
    STRIP_QUADS - u32::from(t < 76)
}

/// A chart-shaped paint scene of quads and lines: the paint allocation
/// floor's.
///
/// [`CHARTS`] charts, each a segment root of [`CHUNKS`] chunk segments of
/// [`CHUNK_BARS`] bars, each chart's last chunk drawing its last bar from
/// the tick; a grid whose lines grow from 5 to [`GRID_LINES`] and a strip
/// whose quads grow from 42 to [`STRIP_QUADS`] (records that grow in the
/// steady phase, which a floor must see); an overlay crosshair the tick
/// moves, by its origin row.
///
/// Every chunk reads a pulse in Paint and draws the same bars whatever it
/// holds, so storing the pulse re-paints every chunk and the cutoff writes
/// nothing.
///
/// With reserves, each node declares the most it draws: a growing node's
/// chunk is its reserve's from mount, and the scratch holds the largest.
/// The strip is the largest node, so with none declared its 43rd quad
/// takes the scratch past what any Paint before it drew.
#[derive(Debug, Clone, Copy)]
pub struct Desk {
    /// The node that places the rest by the tick.
    pub board: NodeId,
    /// The growing grid of lines.
    pub grid: NodeId,
    /// The growing strip of quads.
    pub strip: NodeId,
    /// The overlay crosshair.
    pub cross: NodeId,
}

impl Desk {
    /// Mount the desk under `parent`: its nodes read `tick` and `pulse`,
    /// and declare their reserves when `reserves`.
    ///
    /// # Errors
    ///
    /// As [`Lease::mount`].
    pub fn mount(
        lease: &mut Lease<'_>,
        parent: NodeId,
        tick: &Latest<u64>,
        pulse: &Latest<u64>,
        reserves: bool,
    ) -> Result<Self, NodeError> {
        let reserve = |kind: KindId, count: u32| {
            if reserves {
                RecordReserve::NONE.records(kind, count)
            } else {
                RecordReserve::NONE
            }
        };
        let spec = |kind: u16, segment: SegmentSpec, reserve: RecordReserve| MountSpec {
            reserve,
            ..MountSpec::new(NodeKind::new(kind)).segment(segment)
        };
        let root = SegmentSpec {
            overlay: false,
            root: true,
        };
        let board = lease.mount(
            Some(parent),
            At::End,
            MountSpec::new(NodeKind::new(30)),
            DeskBoard { tick: tick.clone() },
        )?;
        for chart in 0..CHARTS {
            let at = lease.mount(
                Some(board),
                At::End,
                spec(31, root, reserve(KindId::Quad, 1)),
                Chart,
            )?;
            for chunk in 0..CHUNKS {
                let bars = Bars {
                    chunk: chart * CHUNKS + chunk,
                    live: (chunk == CHUNKS - 1).then(|| tick.clone()),
                    pulse: pulse.clone(),
                };
                let segment = SegmentSpec::default();
                lease.mount(
                    Some(at),
                    At::End,
                    spec(32, segment, reserve(KindId::Quad, CHUNK_BARS)),
                    bars,
                )?;
            }
        }
        let grid = lease.mount(
            Some(board),
            At::End,
            spec(
                33,
                SegmentSpec::default(),
                reserve(KindId::Line, GRID_LINES),
            ),
            GridLines { tick: tick.clone() },
        )?;
        let strip = lease.mount(
            Some(board),
            At::End,
            spec(
                34,
                SegmentSpec::default(),
                reserve(KindId::Quad, STRIP_QUADS),
            ),
            Strip { tick: tick.clone() },
        )?;
        let overlay = SegmentSpec {
            overlay: true,
            root: true,
        };
        let cross = lease.mount(
            Some(board),
            At::End,
            spec(35, overlay, reserve(KindId::Line, 2)),
            Cross,
        )?;
        Ok(Self {
            board,
            grid,
            strip,
            cross,
        })
    }
}

/// The desk's top: the charts in three columns, the grid over them, the
/// strip below, and the crosshair at the tick's place.
struct DeskBoard {
    tick: Latest<u64>,
}

impl Body for DeskBoard {
    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let t = rd.latest(&self.tick);
        let width = (CHUNKS * CHUNK_BARS) as f32 * BAR;
        let mut child = cx.first_child();
        let mut index = 0_u32;
        while let Some(at) = child {
            // The charts, then the grid, the strip and the crosshair: half
            // a point (a device pixel) further each tick.
            let (x, y) = match index {
                i if i < CHARTS => ((i % 3) as f32 * width, (i / 3) as f32 * CHART_H),
                i if i == CHARTS + 1 => (0.0, 2.0 * CHART_H + 10.0),
                i if i == CHARTS + 2 => ((t % 1024) as f32 * 0.5, CHART_H),
                _ => (0.0, 0.0),
            };
            cx.place(at, x, y);
            child = cx.next_sibling(at);
            index += 1;
        }
    }
}

/// A chart: its background, and its chunks side by side.
struct Chart;

impl Body for Chart {
    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut x = 0.0;
        while let Some(at) = child {
            cx.place(at, x, 0.0);
            x += CHUNK_BARS as f32 * BAR;
            child = cx.next_sibling(at);
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let width = (CHUNKS * CHUNK_BARS) as f32 * BAR;
        cx.fill_rect([0.0, 0.0, width, CHART_H], Fill::slot(0));
    }
}

/// A chunk's bars; the live chunk's last bar is the tick's.
struct Bars {
    chunk: u32,
    live: Option<Latest<u64>>,
    pulse: Latest<u64>,
}

impl Body for Bars {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let _ = rd.latest(&self.pulse);
        let last = self.live.as_ref().map(|tick| rd.latest(tick));
        for bar in 0..CHUNK_BARS {
            let height = match last {
                Some(t) if bar == CHUNK_BARS - 1 => 10 + (t % 200) as u32,
                _ => 10 + (self.chunk * 37 + bar * 11) % 200,
            };
            let x = bar as f32 * BAR;
            let top = CHART_H - height as f32;
            cx.fill_rect(
                [x, top, x + BAR, CHART_H],
                Fill::slot(1 + (height & 1) as u16),
            );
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

/// `core/focus_1k`'s window and frame.
///
/// A window whose root lays out 1,000 tiles that take the pointer and the
/// focus, in rows of 32. Per frame, on an even frame, a click (a down and
/// its up) on a tile spread over the board, which focuses it; on an odd
/// one, a Tab key's press and release, which moves the focus to the next
/// tile, its scan passing every tile before it in tree order. Then the
/// frame, and the hover's re-test after the present.
pub struct FocusLoad {
    phases: Phases,
    pending: Pending,
    delta: FrameDelta,
    /// The one clock sample every dispatch takes.
    now: Instant,
}

impl FocusLoad {
    /// The tiles.
    const TILES: usize = 1_000;
    /// The tiles in a row.
    const COLUMNS: usize = 32;

    /// `core/focus_1k`: the window, laid out once.
    ///
    /// # Panics
    ///
    /// Never: the root takes every tile.
    #[must_use]
    pub fn focus_1k() -> Self {
        let config = Config {
            cells: 64,
            nodes: Self::TILES + 64,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(
            config,
            || {},
            Board {
                columns: Self::COLUMNS,
            },
        );
        let rows = (Self::TILES / Self::COLUMNS + 1) as u32;
        phases.set_viewport(
            Self::COLUMNS as u32 * PITCH as u32,
            rows * PITCH as u32,
            1.0,
        );
        let root = phases.root();
        for _ in 0..Self::TILES {
            let spec = MountSpec {
                flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS,
                ..MountSpec::new(NodeKind::new(1))
            };
            phases
                .lease()
                .mount(Some(root), At::End, spec, Tile)
                .expect("the root takes tiles");
        }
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
            now: Instant::now(),
        };
        load.frame(0);
        load
    }

    /// Frame `k`; returns whether it showed plus whether a node has the
    /// focus, summed into nothing the frame reads.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let stamp = Stamp::at(self.now);
        if k.is_multiple_of(2) {
            let tile = ((k / 2) as usize).wrapping_mul(7_919) % Self::TILES;
            let (column, row) = (tile % Self::COLUMNS, tile / Self::COLUMNS);
            let at = Point::new(column as f32 * PITCH + 5.0, row as f32 * PITCH + 5.0);
            for pressed in [true, false] {
                let (button, modifiers) = (Button::Primary, Modifiers::NONE);
                self.pending.push(if pressed {
                    Input::Down {
                        button,
                        at,
                        modifiers,
                        stamp,
                    }
                } else {
                    Input::Up {
                        button,
                        at,
                        modifiers,
                        stamp,
                    }
                });
            }
        } else {
            for pressed in [true, false] {
                self.pending.push(Input::Key {
                    key: Key::Named(NamedKey::Tab),
                    code: None,
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                    text: Text::EMPTY,
                    command: None,
                    stamp,
                });
            }
        }
        self.phases.dispatch(&mut self.pending, self.now);
        let shown = self.phases.frame(false, &mut self.delta).shown;
        self.delta.reset();
        self.phases.rehover(self.now);
        u64::from(shown) + u64::from(self.phases.focused().is_some())
    }
}

crate::state! {
    /// [`FocusTabsLoad`]'s active tab page index (`0..FocusTabsLoad::PAGES`).
    struct FocusTabsState {
        active: Local<usize>,
    }
}

/// [`FocusTabsLoad`]'s root: a header field, [`FocusTabsLoad::PAGES`] tab
/// pages (each holding [`FocusTabsLoad::PER_PAGE`] focusable tiles), and a
/// footer field. Only the header, the active page, and the footer are
/// measured; the other pages stay hidden by skipped Measure.
struct TabDeck {
    st: Option<StateId<FocusTabsState>>,
}

impl Body for TabDeck {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let active = self.st.map_or(0, |st| *rd.local(&rd.state(st).active));
        let tile = Constraints::loose(Size::new(PITCH, PITCH));
        let page = Constraints::loose(Size::new(
            FocusTabsLoad::COLUMNS as f32 * PITCH,
            FocusTabsLoad::PAGE_ROWS as f32 * PITCH,
        ));
        let mut child = cx.first_child();
        let mut index = 0usize;
        while let Some(at) = child {
            if index == 0 || index == FocusTabsLoad::PAGES + 1 {
                cx.measure(at, tile);
            } else if index == active + 1 {
                cx.measure(at, page);
            }
            child = cx.next_sibling(at);
            index += 1;
        }
        cx.constraints().max
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let active = self.st.map_or(0, |st| *rd.local(&rd.state(st).active));
        let mut child = cx.first_child();
        let mut index = 0usize;
        while let Some(at) = child {
            if index == 0 {
                cx.place(at, 0.0, 0.0);
            } else if index == active + 1 {
                cx.place(at, 0.0, PITCH);
            } else if index == FocusTabsLoad::PAGES + 1 {
                cx.place(at, 0.0, FocusTabsLoad::FOOTER_Y);
            }
            child = cx.next_sibling(at);
            index += 1;
        }
    }
}

/// `core/focus_tabs_1k`'s window and frame (F-626).
///
/// Four tab pages of 250 focusable tiles each (1,000 page fields total)
/// between an always-shown header field and footer field. Only one middle
/// page (`1` or `2`) is measured at a time, leaving three pages (750 fields)
/// hidden around it. Each 4-frame cycle:
/// - `k % 4 == 0`: clicks the header and presses Tab forward across the
///   leading hidden page(s) into the active page's first field (a hidden
///   first pick: the second scan, `tab_walk`, passes the hidden pages).
/// - `k % 4 == 1`: clicks the footer and presses Shift-Tab backward across
///   the trailing hidden page(s) into the active page's last field (the
///   same, backwards).
/// - `k % 4 == 2`: presses Tab forward from the active page's last field
///   across the trailing hidden page(s) to the footer (the same).
/// - `k % 4 == 3`: clicks the active page's first field, then switches the
///   active tab (`1 <-> 2`), hiding the focused page and showing the other
///   so `frame` unmeasures the hidden subtree and `rehover` runs
///   `check_hidden` focus fallback.
pub struct FocusTabsLoad {
    phases: Phases,
    pending: Pending,
    delta: FrameDelta,
    st: StateId<FocusTabsState>,
    active: usize,
    /// The one clock sample every dispatch takes.
    now: Instant,
}

impl FocusTabsLoad {
    /// Tab pages in the deck.
    const PAGES: usize = 4;
    /// Focusable fields per page (`4 * 250 = 1,000`).
    const PER_PAGE: usize = 250;
    /// Fields per row inside a page.
    const COLUMNS: usize = 32;
    /// Rows needed for [`Self::PER_PAGE`] fields (`ceil(250 / 32) = 8`).
    const PAGE_ROWS: usize = Self::PER_PAGE.div_ceil(Self::COLUMNS);
    /// Y coordinate of the footer field below the active page.
    const FOOTER_Y: f32 = (Self::PAGE_ROWS as f32 + 2.0) * PITCH;

    /// `core/focus_tabs_1k`: the window, laid out once with page `1` active
    /// and pages `0`, `2`, `3` (750 fields) hidden.
    ///
    /// # Panics
    ///
    /// Never: the root takes every page and field.
    #[must_use]
    pub fn focus_tabs_1k() -> Self {
        let config = Config {
            cells: 64,
            nodes: Self::PAGES * Self::PER_PAGE + 64,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, TabDeck { st: None });
        let root = phases.root();
        let st = {
            let mut lease = phases.lease();
            let st = lease.insert_state(|cx| FocusTabsState {
                active: cx.local(1),
            });
            lease.body_mut::<TabDeck>(root).expect("root is TabDeck").st = Some(st);
            lease
                .set_flags(root, NodeFlags::KEYS)
                .expect("root takes KEYS");
            st
        };
        phases.set_viewport(
            Self::COLUMNS as u32 * PITCH as u32,
            (Self::PAGE_ROWS as u32 + 4) * PITCH as u32,
            1.0,
        );
        let tile_spec = || MountSpec {
            flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS,
            ..MountSpec::new(NodeKind::new(1))
        };
        phases
            .lease()
            .mount(Some(root), At::End, tile_spec(), Tile)
            .expect("header mounts");
        for _ in 0..Self::PAGES {
            let page = phases
                .lease()
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(2)),
                    Board {
                        columns: Self::COLUMNS,
                    },
                )
                .expect("page mounts");
            for _ in 0..Self::PER_PAGE {
                phases
                    .lease()
                    .mount(Some(page), At::End, tile_spec(), Tile)
                    .expect("field mounts");
            }
        }
        phases
            .lease()
            .mount(Some(root), At::End, tile_spec(), Tile)
            .expect("footer mounts");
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
            st,
            active: 1,
            now: Instant::now(),
        };
        // Initial frame lays out header, page 1, and footer while leaving
        // pages 0, 2, and 3 built-but-unmeasured (hidden).
        let _ = load.phases.frame(false, &mut load.delta);
        load.delta.reset();
        load.phases.rehover(load.now);
        load
    }

    fn push_click(&mut self, at: Point, stamp: Stamp) {
        let (button, modifiers) = (Button::Primary, Modifiers::NONE);
        self.pending.push(Input::Down {
            button,
            at,
            modifiers,
            stamp,
        });
        self.pending.push(Input::Up {
            button,
            at,
            modifiers,
            stamp,
        });
    }

    fn push_tab(&mut self, modifiers: Modifiers, stamp: Stamp) {
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(NamedKey::Tab),
                code: None,
                pressed,
                repeat: false,
                modifiers,
                text: Text::EMPTY,
                command: None,
                stamp,
            });
        }
    }

    /// Frame `k`; returns whether it showed plus whether a node has the
    /// focus, summed into nothing the frame reads.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let stamp = Stamp::at(self.now);
        match k % 4 {
            0 => {
                self.push_click(Point::new(5.0, 5.0), stamp);
                self.push_tab(Modifiers::NONE, stamp);
                self.phases.dispatch(&mut self.pending, self.now);
            }
            1 => {
                self.push_click(Point::new(5.0, Self::FOOTER_Y + 5.0), stamp);
                self.push_tab(Modifiers::SHIFT, stamp);
                self.phases.dispatch(&mut self.pending, self.now);
            }
            2 => {
                self.push_tab(Modifiers::NONE, stamp);
                self.phases.dispatch(&mut self.pending, self.now);
            }
            _ => {
                self.push_click(Point::new(5.0, PITCH + 5.0), stamp);
                self.phases.dispatch(&mut self.pending, self.now);
                self.active = if self.active == 1 { 2 } else { 1 };
                let next = self.active;
                let st = self.st;
                self.phases.lease().update(st, |state, marks| {
                    state.active.set(marks, next);
                });
            }
        }
        let shown = self.phases.frame(false, &mut self.delta).shown;
        self.delta.reset();
        self.phases.rehover(self.now);
        u64::from(shown) + u64::from(self.phases.focused().is_some())
    }
}

/// [`FocusScopesLoad`]'s root: each child one row high, one under another.
struct Stacked;

impl Body for Stacked {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let row = Constraints::loose(Size::new(FocusScopesLoad::COLUMNS as f32 * PITCH, PITCH));
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, row);
            child = cx.next_sibling(at);
        }
        cx.constraints().max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let (mut child, mut y) = (cx.first_child(), 0.0);
        while let Some(at) = child {
            cx.place(at, 0.0, y);
            y += PITCH;
            child = cx.next_sibling(at);
        }
    }
}

/// A focus scope in one row: the left and right arrows, Home and End.
struct ScopeRow(Board);

impl Body for ScopeRow {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.0.measure(rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        self.0.place(rd, cx);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Key {
            key: Key::Named(key),
            pressed: true,
            ..
        } = *event
        else {
            return Handled::No;
        };
        let step = match key {
            NamedKey::ArrowRight => ScopeStep::Next,
            NamedKey::ArrowLeft => ScopeStep::Back,
            NamedKey::Home => ScopeStep::First,
            NamedKey::End => ScopeStep::Last,
            _ => return Handled::No,
        };
        cx.focus_step_in_scope(step, false);
        Handled::Yes
    }
}

/// `core/focus_scopes_1k`'s window and frame: Tab with Full Keyboard Access
/// off (as macOS starts), past focus scopes of controls, into a scope of
/// fields and through a row with a Tab order of its own.
///
/// Between a header field and a footer field: 31 toolbars, each a scope
/// of 32 controls (992 in all); a scope of 32 fields (the choices); 8 rows
/// of 32 labels, which take no focus (256 in all); a row of 8 fields whose
/// Tab order is theirs reversed. Each 4-frame cycle:
/// - `k % 4 == 0`: clicks the header and presses Tab: past the toolbars
///   into the choices, at the one the focus left last.
/// - `k % 4 == 1`: presses Home, then the right arrow: two steps in the
///   choices.
/// - `k % 4 == 2`: presses Tab: out of the choices, past the labels, into
///   the row, at its order's first (its last field).
/// - `k % 4 == 3`: presses Tab, then Shift-Tab, along the row's order.
///
/// Its toolbars say they are controls (`TAB_CONTROL` on the scope), so
/// Tab passes each whole; [`Self::unmarked`] leaves that out, and Tab finds
/// each toolbar has no member it can take.
pub struct FocusScopesLoad {
    phases: Phases,
    pending: Pending,
    delta: FrameDelta,
    /// The one clock sample every dispatch takes.
    now: Instant,
}

impl FocusScopesLoad {
    /// Toolbars between the header and the choices.
    const TOOLBARS: usize = 31;
    /// Controls in a toolbar, fields in the choices: one row each.
    const COLUMNS: usize = 32;
    /// Fields in the ordered row.
    const ORDERED: usize = 8;
    /// Rows of labels between the choices and the ordered row: the nodes
    /// with no focus that Tab passes after the focus, as most of a window's
    /// nodes are.
    const LABELS: usize = 8;

    /// `core/focus_scopes_1k`: the window, laid out once, its toolbars
    /// scopes of controls.
    #[must_use]
    pub fn focus_scopes_1k() -> Self {
        Self::new(NodeFlags::TAB_CONTROL)
    }

    /// The same window with its toolbars not marked as controls.
    #[must_use]
    pub fn unmarked() -> Self {
        Self::new(NodeFlags::NONE)
    }

    /// The window; each toolbar's scope takes `toolbar` besides the scope's
    /// own flags.
    ///
    /// # Panics
    ///
    /// Never: the root takes every row and field.
    fn new(toolbar: NodeFlags) -> Self {
        let rows = Self::TOOLBARS + 4 + Self::LABELS;
        let config = Config {
            cells: 64,
            nodes: (Self::TOOLBARS + Self::LABELS) * (Self::COLUMNS + 1)
                + Self::COLUMNS
                + Self::ORDERED
                + 64,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, Stacked);
        phases.set_full_keyboard_access(false);
        phases.set_viewport(
            Self::COLUMNS as u32 * PITCH as u32,
            rows as u32 * PITCH as u32,
            1.0,
        );
        Self::mount(&mut phases.lease(), toolbar);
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
            now: Instant::now(),
        };
        let _ = load.phases.frame(false, &mut load.delta);
        load.delta.reset();
        load.phases.rehover(load.now);
        load
    }

    /// The window's nodes under the root.
    fn mount(lease: &mut Lease<'_>, toolbar: NodeFlags) {
        let root = lease.root();
        lease
            .set_flags(root, NodeFlags::KEYS)
            .expect("root takes KEYS");
        let field = NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS;
        let scope = NodeFlags::FOCUS_SCOPE | NodeFlags::FOCUSABLE | NodeFlags::KEYS;
        Self::fields(lease, root, 1, field);
        for _ in 0..Self::TOOLBARS {
            let bar = Self::row(lease, scope | toolbar);
            Self::fields(lease, bar, Self::COLUMNS, field | NodeFlags::TAB_CONTROL);
        }
        let choices = Self::row(lease, scope);
        Self::fields(lease, choices, Self::COLUMNS, field);
        for _ in 0..Self::LABELS {
            let labels = Self::row(lease, NodeFlags::NONE);
            Self::fields(lease, labels, Self::COLUMNS, NodeFlags::NONE);
        }
        let ordered = Self::row(lease, NodeFlags::NONE);
        let mut order = Self::fields(lease, ordered, Self::ORDERED, field);
        order.reverse();
        lease.set_tab_order(ordered, &order);
        Self::fields(lease, root, 1, field);
    }

    /// A row under the root: a scope when `flags` say so.
    fn row(lease: &mut Lease<'_>, flags: NodeFlags) -> NodeId {
        let root = lease.root();
        let spec = MountSpec {
            flags,
            ..MountSpec::new(NodeKind::new(2))
        };
        let board = Board {
            columns: Self::COLUMNS,
        };
        let row = if flags.contains(NodeFlags::FOCUS_SCOPE) {
            lease.mount(Some(root), At::End, spec, ScopeRow(board))
        } else {
            lease.mount(Some(root), At::End, spec, board)
        };
        row.expect("a row mounts")
    }

    /// `n` fields with `flags` under `at`.
    fn fields(lease: &mut Lease<'_>, at: NodeId, n: usize, flags: NodeFlags) -> Vec<NodeId> {
        let spec = MountSpec {
            flags,
            ..MountSpec::new(NodeKind::new(1))
        };
        (0..n)
            .map(|_| lease.mount(Some(at), At::End, spec, Tile))
            .collect::<Result<_, _>>()
            .expect("a field mounts")
    }

    fn push_key(&mut self, key: NamedKey, modifiers: Modifiers, stamp: Stamp) {
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: false,
                modifiers,
                text: Text::EMPTY,
                command: None,
                stamp,
            });
        }
    }

    /// Frame `k`; returns whether it showed plus whether a node has the
    /// focus, summed into nothing the frame reads.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let stamp = Stamp::at(self.now);
        let none = Modifiers::NONE;
        match k % 4 {
            0 => {
                let (button, at) = (Button::Primary, Point::new(5.0, 5.0));
                self.pending.push(Input::Down {
                    button,
                    at,
                    modifiers: none,
                    stamp,
                });
                self.pending.push(Input::Up {
                    button,
                    at,
                    modifiers: none,
                    stamp,
                });
                self.push_key(NamedKey::Tab, none, stamp);
            }
            1 => {
                self.push_key(NamedKey::Home, none, stamp);
                self.push_key(NamedKey::ArrowRight, none, stamp);
            }
            2 => self.push_key(NamedKey::Tab, none, stamp),
            _ => {
                self.push_key(NamedKey::Tab, none, stamp);
                self.push_key(NamedKey::Tab, Modifiers::SHIFT, stamp);
            }
        }
        self.phases.dispatch(&mut self.pending, self.now);
        let shown = self.phases.frame(false, &mut self.delta).shown;
        self.delta.reset();
        self.phases.rehover(self.now);
        u64::from(shown) + u64::from(self.phases.focused().is_some())
    }
}

/// One node in [`KeyRouteLoad`]'s depth-8 focus chain: counts delivered key
/// events and passes them on (`Handled::No`).
struct KeyRouteNode {
    keys: u64,
}

impl Body for KeyRouteNode {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            cx.measure(child, cx.constraints());
        }
        Size::new(PITCH, PITCH)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 0.0, 0.0);
        }
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Key { .. }) {
            self.keys += 1;
        }
        Handled::No
    }
}

/// `core/key_route`'s window and frame (MT-24a, MT-D2 §6.1).
///
/// A focused leaf nested 8 levels deep beneath alternating `KEYS` and plain
/// ancestors with no `HOTKEYS` node mounted. Each frame dispatches an
/// unhandled key press and release along the key route so key-route changes
/// (in-place focus path walk, F-494 ownership, MT-24 preempt/last-stop) can
/// be measured directly against their base with zero allocations.
pub struct KeyRouteLoad {
    phases: Phases,
    pending: Pending,
    root: NodeId,
    /// The one clock sample every dispatch takes.
    now: Instant,
}

impl KeyRouteLoad {
    /// Ancestor wrappers between root and the focused leaf (depth 8 total).
    const WRAPPERS: usize = 6;

    /// `core/key_route`: the window, laid out once with the leaf focused.
    ///
    /// # Panics
    ///
    /// Never: the tree has 8 nodes and capacity for 64.
    #[must_use]
    pub fn new() -> Self {
        Self::with_leaf().0
    }

    /// The window of [`Self::new`] and its focused leaf.
    fn with_leaf() -> (Self, NodeId) {
        let config = Config {
            cells: 16,
            nodes: 64,
            rows: 16,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, KeyRouteNode { keys: 0 });
        phases.set_viewport(64, 64, 1.0);
        let root = phases.root();
        phases
            .lease()
            .set_flags(root, NodeFlags::KEYS)
            .expect("root takes KEYS");
        let mut parent = root;
        for depth in 0..Self::WRAPPERS {
            let flags = if depth.is_multiple_of(2) {
                NodeFlags::KEYS
            } else {
                NodeFlags::NONE
            };
            let spec = MountSpec {
                flags,
                ..MountSpec::new(NodeKind::new(1))
            };
            parent = phases
                .lease()
                .mount(Some(parent), At::End, spec, KeyRouteNode { keys: 0 })
                .expect("wrapper mounts");
        }
        let leaf_spec = MountSpec {
            flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE,
            ..MountSpec::new(NodeKind::new(2))
        };
        let leaf = phases
            .lease()
            .mount(Some(parent), At::End, leaf_spec, KeyRouteNode { keys: 0 })
            .expect("leaf mounts");
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 4 << 10,
            segments: 8,
            runs: 8,
            edits: 8,
            ids: 8,
        });
        let now = Instant::now();
        let _ = phases.frame(false, &mut delta);
        delta.reset();
        phases.rehover(now);
        phases.lease().focus(Some(leaf));
        let mut pending = Pending::new();
        phases.dispatch(&mut pending, now);
        let load = Self {
            phases,
            pending,
            root,
            now,
        };
        (load, leaf)
    }

    /// Frame `k`: dispatch one unhandled key press and release along the
    /// focus path; returns the root's cumulative key count.
    #[inline]
    pub fn frame(&mut self, _k: u64) -> u64 {
        let stamp = Stamp::at(self.now);
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Character('x'),
                code: Some(KeyCode::KEY_X),
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: Text::EMPTY,
                command: None,
                stamp,
            });
        }
        self.phases.dispatch(&mut self.pending, self.now);
        self.phases
            .body::<KeyRouteNode>(self.root)
            .map_or(0, |node| node.keys)
    }
}

impl Default for KeyRouteLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// `core/key_route_deadline`'s window and frame (1.3 P0, MT-D2 §3.5): what
/// a held node deadline costs the input path.
///
/// [`KeyRouteLoad`]'s window, whose focused leaf holds a deadline an hour
/// away ([`Lease::arm_deadline`]). Each frame dispatches a pointer move over
/// the leaf (to one of two spots, so it moves every frame) and the same
/// unhandled key press and release, then reads the window's next deadline
/// as the host does after each dispatch to plan its wake. A held deadline
/// keeps the window armed, so every dispatch checks the deadline table
/// before each input and at its end, and none is due: the deadline never
/// fires. A dispatch with no input, or a re-arm, is not measured here.
pub struct KeyRouteDeadlineLoad {
    route: KeyRouteLoad,
}

impl KeyRouteDeadlineLoad {
    /// How far ahead the leaf's deadline is: past any run of the load.
    const AHEAD: std::time::Duration = std::time::Duration::from_hours(1);

    /// `core/key_route_deadline`: [`KeyRouteLoad::new`]'s window with the
    /// leaf's deadline held.
    ///
    /// # Panics
    ///
    /// Never: the table is empty, so the arm is taken.
    #[must_use]
    pub fn new() -> Self {
        let (mut route, leaf) = KeyRouteLoad::with_leaf();
        let held = route.now + Self::AHEAD;
        assert!(
            route.phases.lease().arm_deadline(leaf, Some(held)),
            "an empty table takes the leaf's deadline"
        );
        route.phases.dispatch(&mut route.pending, route.now);
        Self { route }
    }

    /// The deadline the leaf holds, while it holds it.
    #[must_use]
    pub fn held(&self) -> Option<Instant> {
        self.route.phases.next_deadline()
    }

    /// Frame `k`: a pointer move over the leaf, then [`KeyRouteLoad::frame`]'s
    /// key press and release, in one dispatch, then the next deadline's
    /// read ([`Phases::next_deadline`]); returns the root's cumulative key
    /// count.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        self.route.pending.push(Input::Move {
            at: Point::new(2.0 + (k % 2) as f32 * 4.0, 5.0),
            stamp: Stamp::at(self.route.now),
        });
        let keys = self.route.frame(k);
        std::hint::black_box(self.route.phases.next_deadline());
        keys
    }
}

impl Default for KeyRouteDeadlineLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// How many key homes a `core/key_route_unfocused*` window names, and
/// which of them hears a key with nothing focused (F-932).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnfocusedHomes {
    /// `core/key_route_unfocused`: none named; a press goes to the key root.
    None,
    /// `core/key_route_unfocused_home`: one named, which hears a press
    /// first, then the key root.
    One,
    /// `core/key_route_unfocused_homes_4`: four named, the three newest on
    /// sleeping pages (a tab view's hidden pages), so a press passes over
    /// them to the oldest, then the key root.
    FourOldestHears,
    /// `core/key_route_unfocused_stale_4`: four named, then unmounted, with
    /// no naming since to free their places: a press passes over the four
    /// stale ids to the key root.
    FourStale,
}

/// A tab view's deck for [`KeyRouteUnfocusedLoad`]: shows its first page
/// and puts the others to sleep, as a tab view puts its hidden pages. Its
/// Measure leaves the sleeping pages out, as it must (a sleeping child is
/// never measured), so they are hidden by the layout too; a key home's
/// check tests the sleep before the layout, so a press passes over a
/// sleeping home without the layout walk. The load's test asks the core
/// that the three pages sleep, so a deck that stopped putting them to
/// sleep fails it rather than turn the row into homes hidden by the layout
/// alone.
struct KeyHomeDeck {
    pages: [Option<NodeId>; KeyRouteUnfocusedLoad::HOMES],
}

impl Body for KeyHomeDeck {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        for (i, page) in self.pages.into_iter().enumerate() {
            if let Some(page) = page {
                cx.set_child_awake(page, i == 0);
            }
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(page) = self.pages[0] {
            cx.measure(page, cx.constraints());
        }
        Size::new(PITCH, PITCH)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(page) = self.pages[0] {
            cx.place(page, 0.0, 0.0);
        }
    }
}

/// `core/key_route_unfocused*`'s window and frame (F-932's no-focus route,
/// booked with F-1012): what a key press costs with nothing focused, by
/// the key homes a window names ([`UnfocusedHomes`]).
///
/// [`KeyRouteLoad`]'s root and six alternating `KEYS` and plain wrappers,
/// then a deck of four pages, each holding one `KEYS` leaf nine levels
/// deep; only the first page is awake. Nothing is focused. Each frame
/// dispatches the same unhandled key press and release as
/// [`KeyRouteLoad::frame`]: the press goes to the key home that may hear
/// it, if any, at its walked origin, then to the root; its unrecorded
/// release goes to no node. Each frame checks, in debug builds, that the
/// press took its row's route, so a row cannot measure an empty path.
pub struct KeyRouteUnfocusedLoad {
    phases: Phases,
    pending: Pending,
    root: NodeId,
    homes: [NodeId; Self::HOMES],
    which: UnfocusedHomes,
    /// Frames dispatched: each one's press reaches the root.
    frames: u64,
    /// The one clock sample every dispatch takes.
    now: Instant,
}

impl KeyRouteUnfocusedLoad {
    /// The deck's pages, and the most key homes a window keeps.
    const HOMES: usize = 4;

    /// The window for `which`, laid out once, with its homes named (and,
    /// for [`UnfocusedHomes::FourStale`], unmounted) and nothing focused.
    ///
    /// # Panics
    ///
    /// Never: the tree has 16 nodes and capacity for 64.
    #[must_use]
    pub fn new(which: UnfocusedHomes) -> Self {
        let config = Config {
            cells: 16,
            nodes: 64,
            rows: 16,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, KeyRouteNode { keys: 0 });
        phases.set_viewport(64, 64, 1.0);
        let root = phases.root();
        phases
            .lease()
            .set_flags(root, NodeFlags::KEYS)
            .expect("root takes KEYS");
        let mut parent = root;
        for depth in 0..KeyRouteLoad::WRAPPERS {
            let flags = if depth.is_multiple_of(2) {
                NodeFlags::KEYS
            } else {
                NodeFlags::NONE
            };
            let spec = MountSpec {
                flags,
                ..MountSpec::new(NodeKind::new(1))
            };
            parent = phases
                .lease()
                .mount(Some(parent), At::End, spec, KeyRouteNode { keys: 0 })
                .expect("wrapper mounts");
        }
        let deck_spec = MountSpec::new(NodeKind::new(3));
        let deck = phases
            .lease()
            .mount(
                Some(parent),
                At::End,
                deck_spec,
                KeyHomeDeck {
                    pages: [None; Self::HOMES],
                },
            )
            .expect("the deck mounts");
        let mut pages = [None; Self::HOMES];
        let homes = std::array::from_fn(|i| {
            let page = phases
                .lease()
                .mount(
                    Some(deck),
                    At::End,
                    MountSpec::new(NodeKind::new(1)),
                    KeyRouteNode { keys: 0 },
                )
                .expect("a page mounts");
            pages[i] = Some(page);
            let home_spec = MountSpec {
                flags: NodeFlags::KEYS,
                ..MountSpec::new(NodeKind::new(2))
            };
            phases
                .lease()
                .mount(Some(page), At::End, home_spec, KeyRouteNode { keys: 0 })
                .expect("a home mounts")
        });
        {
            let mut lease = phases.lease();
            lease
                .body_mut::<KeyHomeDeck>(deck)
                .expect("the deck's body")
                .pages = pages;
            lease.dirty(deck, LaneBits::from_bits(1 << BUILD));
        }
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 4 << 10,
            segments: 8,
            runs: 8,
            edits: 8,
            ids: 8,
        });
        let now = Instant::now();
        let _ = phases.frame(false, &mut delta);
        delta.reset();
        phases.rehover(now);
        let named: &[NodeId] = match which {
            UnfocusedHomes::None => &[],
            UnfocusedHomes::One => &homes[..1],
            UnfocusedHomes::FourOldestHears | UnfocusedHomes::FourStale => &homes,
        };
        for &home in named {
            phases.lease().set_key_home(home, true);
        }
        if which == UnfocusedHomes::FourStale {
            for home in homes {
                phases.lease().unmount(home).expect("a home unmounts");
            }
            let _ = phases.frame(false, &mut delta);
            delta.reset();
        }
        let mut pending = Pending::new();
        phases.dispatch(&mut pending, now);
        Self {
            phases,
            pending,
            root,
            homes,
            which,
            frames: 0,
            now,
        }
    }

    /// The key home a press would go to now ([`Lease::key_home`]).
    #[must_use]
    pub fn key_home(&mut self) -> Option<NodeId> {
        self.phases.lease().key_home()
    }

    /// Keys `node` has heard, or `None` once it is unmounted.
    fn keys(&self, node: NodeId) -> Option<u64> {
        self.phases.body::<KeyRouteNode>(node).map(|n| n.keys)
    }

    /// Whether every press so far took this row's route: each reached the
    /// root, the hearing home (the oldest named) heard each first, and no
    /// other home heard one.
    fn took_its_route(&self, root_keys: u64) -> bool {
        let hears = match self.which {
            UnfocusedHomes::One | UnfocusedHomes::FourOldestHears => Some(self.homes[0]),
            UnfocusedHomes::None | UnfocusedHomes::FourStale => None,
        };
        let homes_heard = self.homes.iter().all(|&home| {
            let want = if Some(home) == hears { self.frames } else { 0 };
            self.keys(home).is_none_or(|keys| keys == want)
        });
        let stale_gone = self.which != UnfocusedHomes::FourStale
            || self.homes.iter().all(|&home| self.keys(home).is_none());
        root_keys == self.frames
            && homes_heard
            && stale_gone
            && hears.is_none_or(|home| self.keys(home) == Some(self.frames))
    }

    /// Frame `k`: one unhandled key press and release with nothing
    /// focused; returns the root's cumulative key count. Debug builds check
    /// the press's route.
    #[inline]
    pub fn frame(&mut self, _k: u64) -> u64 {
        let stamp = Stamp::at(self.now);
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Character('x'),
                code: Some(KeyCode::KEY_X),
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: Text::EMPTY,
                command: None,
                stamp,
            });
        }
        self.phases.dispatch(&mut self.pending, self.now);
        self.frames += 1;
        let keys = self
            .phases
            .body::<KeyRouteNode>(self.root)
            .map_or(0, |node| node.keys);
        debug_assert!(
            self.took_its_route(keys),
            "{:?}: a press did not take its route (root heard {keys} of {})",
            self.which,
            self.frames
        );
        keys
    }
}

/// Focused field node for `core/key_route_typing` (handles plain keys) and
/// `core/key_route_both` (declines so the press reaches `Pass::LastStop`).
struct KeyRouteFieldNode {
    handles: bool,
    keys: u64,
}

impl Body for KeyRouteFieldNode {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.measure(id, Constraints::tight(Size::new(64.0, 64.0)));
            child = cx.next_sibling(id);
        }
        Size::new(64.0, 64.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.place(id, 0.0, 0.0);
            child = cx.next_sibling(id);
        }
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Key { .. }) {
            self.keys += 1;
            if self.handles {
                return Handled::Yes;
            }
        }
        Handled::No
    }
}

/// Preempt lookup strategy inside the benchmark `HOTKEYS` node (`MT-D2 §6.1`).
enum PreemptTable {
    /// Sorted 32-row table probed by binary search (the contract's ≤ 32-row cap).
    Binary32([(u16, u8); 32]),
    /// Planted sensitivity control: linear scan over 4,096 rows on every `Pass::Preempt`.
    Linear4096(Box<[(u16, u8)]>),
}

/// Benchmark `HOTKEYS` node mounted in `core/key_route_typing` and
/// `core/key_route_both` (`MT-D2 §6.1`).
struct KeyRouteHotkeysNode {
    table: PreemptTable,
    preempts: u64,
    last_stops: u64,
    probes: u64,
}

impl KeyRouteHotkeysNode {
    fn binary_32() -> Self {
        // 32 distinct sorted (KeyCode, Modifiers) preempt chords, none matching plain KEY_X.
        let mut rows = [(0_u16, 0_u8); 32];
        for (i, row) in rows.iter_mut().enumerate() {
            // HID usages 0x3A..=0x59 (F1 to F12, then Print Screen through
            // the keypad), each with Super alone: none is a plain KEY_X.
            *row = (0x3A + (i as u16), 1 << 3);
        }
        Self {
            table: PreemptTable::Binary32(rows),
            preempts: 0,
            last_stops: 0,
            probes: 0,
        }
    }

    fn planted_linear_4096() -> Self {
        let rows: Vec<(u16, u8)> = (0..4_096_u16).map(|i| (0x0100 + i, 1 << 3)).collect();
        Self {
            table: PreemptTable::Linear4096(rows.into_boxed_slice()),
            preempts: 0,
            last_stops: 0,
            probes: 0,
        }
    }
}

impl Body for KeyRouteHotkeysNode {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Key {
            pressed: true,
            modifiers,
            ..
        } = *event
        {
            match cx.pass() {
                Pass::Preempt => {
                    self.preempts += 1;
                    let needle = (
                        cx.key_code().map_or(0, |c| c.0),
                        u8::from(modifiers.contains(Modifiers::SUPER)) << 3
                            | u8::from(modifiers.contains(Modifiers::SHIFT)),
                    );
                    let matched = match &self.table {
                        PreemptTable::Binary32(rows) => rows
                            .binary_search_by(|row| {
                                self.probes += 1;
                                row.cmp(&needle)
                            })
                            .is_ok(),
                        PreemptTable::Linear4096(rows) => {
                            let mut hit = false;
                            for row in rows {
                                self.probes += 1;
                                if *row == needle {
                                    hit = true;
                                    break;
                                }
                            }
                            hit
                        }
                    };
                    if matched {
                        return Handled::Yes;
                    }
                }
                Pass::LastStop => {
                    self.last_stops += 1;
                }
                Pass::Route | Pass::Direct => {}
            }
        }
        Handled::No
    }
}

/// MT-24's key-route benchmark arms (`MT-D2 §6.1`):
/// - [`Self::typing`]: `core/key_route_typing` — `H` mounted with
///   `hotkeys_preempt: true` (32 sorted preempt rows) while typing into a
///   focused `TEXT_ENTRY` field that handles the key (`Preempt` miss →
///   focused field handles `Route` + `Direct` release).
/// - [`Self::both`]: `core/key_route_both` — `H` mounted with
///   `hotkeys_preempt: true` (32 sorted preempt rows) on an unhandled press
///   that hits both `Pass::Preempt` and `Pass::LastStop`.
/// - [`Self::planted_linear_scan`]: sensitivity control with a planted
///   4,096-row linear scan inside `H`'s `Pass::Preempt` match.
pub struct KeyRouteHotkeysLoad {
    phases: Phases,
    pending: Pending,
    hotkeys: NodeId,
    leaf: NodeId,
    now: Instant,
}

impl KeyRouteHotkeysLoad {
    /// `core/key_route_typing`: `H` mounted (`hotkeys_preempt: true`) while
    /// typing into a focused `TEXT_ENTRY` field.
    ///
    /// # Panics
    ///
    /// Never: the tree has 9 nodes and capacity for 64.
    #[must_use]
    pub fn typing() -> Self {
        Self::build(true, KeyRouteHotkeysNode::binary_32())
    }

    /// `core/key_route_both`: `H` mounted (`hotkeys_preempt: true`) with an
    /// unhandled press traversing `Preempt` → `Route` → `LastStop`.
    ///
    /// # Panics
    ///
    /// Never: the tree has 9 nodes and capacity for 64.
    #[must_use]
    pub fn both() -> Self {
        Self::build(false, KeyRouteHotkeysNode::binary_32())
    }

    /// Planted sensitivity control (`MT-D2 §6.1`): `core/key_route_typing`
    /// with a 4,096-row linear scan in `H`'s preempt match.
    ///
    /// # Panics
    ///
    /// Never: the tree has 9 nodes and capacity for 64.
    #[must_use]
    pub fn planted_linear_scan() -> Self {
        Self::build(true, KeyRouteHotkeysNode::planted_linear_4096())
    }

    fn build(field_handles: bool, hotkeys_body: KeyRouteHotkeysNode) -> Self {
        let config = Config {
            cells: 16,
            nodes: 64,
            rows: 16,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, KeyRouteNode { keys: 0 });
        phases.set_viewport(64, 64, 1.0);
        let root = phases.root();
        phases
            .lease()
            .set_flags(root, NodeFlags::KEYS)
            .expect("root takes KEYS");
        let mut parent = root;
        for depth in 0..KeyRouteLoad::WRAPPERS {
            let flags = if depth.is_multiple_of(2) {
                NodeFlags::KEYS
            } else {
                NodeFlags::NONE
            };
            let spec = MountSpec {
                flags,
                ..MountSpec::new(NodeKind::new(1))
            };
            parent = phases
                .lease()
                .mount(Some(parent), At::End, spec, KeyRouteNode { keys: 0 })
                .expect("wrapper mounts");
        }
        let hotkeys = phases
            .lease()
            .mount(
                Some(root),
                At::End,
                MountSpec {
                    flags: NodeFlags::HOTKEYS,
                    hotkeys_preempt: true,
                    ..MountSpec::new(NodeKind::new(3))
                },
                hotkeys_body,
            )
            .expect("hotkeys mounts");
        let leaf_flags = if field_handles {
            NodeFlags::POINTER
                | NodeFlags::FOCUSABLE
                | NodeFlags::CLICK_FOCUS
                | NodeFlags::TEXT_ENTRY
        } else {
            NodeFlags::POINTER | NodeFlags::FOCUSABLE
        };
        let leaf = phases
            .lease()
            .mount(
                Some(parent),
                At::End,
                MountSpec {
                    flags: leaf_flags,
                    ..MountSpec::new(NodeKind::new(2))
                },
                KeyRouteFieldNode {
                    handles: field_handles,
                    keys: 0,
                },
            )
            .expect("leaf mounts");
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 4 << 10,
            segments: 8,
            runs: 8,
            edits: 8,
            ids: 8,
        });
        let now = Instant::now();
        let _ = phases.frame(false, &mut delta);
        delta.reset();
        phases.rehover(now);
        phases.lease().focus(Some(leaf));
        let mut pending = Pending::new();
        phases.dispatch(&mut pending, now);
        Self {
            phases,
            pending,
            hotkeys,
            leaf,
            now,
        }
    }

    /// Frame `k`: dispatch one physical key press and release (`KeyCode::KEY_X`)
    /// through the hotkey-equipped tree; returns a combined delivery count.
    #[inline]
    pub fn frame(&mut self, _k: u64) -> u64 {
        let stamp = Stamp::at(self.now);
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Character('x'),
                code: Some(KeyCode::KEY_X),
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: Text::EMPTY,
                command: None,
                stamp,
            });
        }
        self.phases.dispatch(&mut self.pending, self.now);
        let h = self
            .phases
            .body::<KeyRouteHotkeysNode>(self.hotkeys)
            .map_or(0, |n| n.preempts + n.last_stops);
        let l = self
            .phases
            .body::<KeyRouteFieldNode>(self.leaf)
            .map_or(0, |n| n.keys);
        h + l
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

/// The grid's lines across the charts, [`grid_lines`] of the tick.
struct GridLines {
    tick: Latest<u64>,
}

impl Body for GridLines {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let lines = grid_lines(rd.latest(&self.tick));
        let width = (3 * CHUNKS * CHUNK_BARS) as f32 * BAR;
        for line in 0..lines {
            let y = (line as f32 + 0.5) * 2.0 * CHART_H / lines as f32;
            cx.draw_line([0.0, y], [width, y], 1.0, Fill::slot(3));
        }
    }
}

/// The strip's quads, [`strip_quads`] of the tick.
struct Strip {
    tick: Latest<u64>,
}

impl Body for Strip {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for quad in 0..strip_quads(rd.latest(&self.tick)) {
            let x = quad as f32 * 12.0;
            cx.fill_rect([x, 0.0, x + 10.0, 8.0], Fill::slot(4));
        }
    }
}

/// The crosshair: two lines about its origin, moved by its place.
struct Cross;

impl Body for Cross {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.draw_line([0.0, -CHART_H], [0.0, CHART_H], 1.0, Fill::slot(5));
        cx.draw_line([-50.0, 0.0], [50.0, 0.0], 1.0, Fill::slot(5));
    }
}

/// What a [`PaintLoad`] frame changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintKind {
    /// `core/paint_tick`: the tick moves on. Each chart's live chunk
    /// re-records, the crosshair moves by its origin row, and the grid and
    /// the strip re-paint what they hold (until they grow).
    Tick,
    /// `core/paint_equal`: the pulse moves on. Every chunk re-paints the
    /// bars it holds, and the cutoff writes nothing.
    Equal,
    /// `core/paint_full`: a FULL frame, which replays every segment, every
    /// origin row and the palette from the store.
    Full,
    /// `core/paint_tick_full`: the tick moves on and the frame is FULL, as
    /// a renderer's resync of a live window is: each FULL replays the live
    /// chunks the tick wrote since the last, and every other segment from
    /// the store.
    TickFull,
}

/// `core/paint_*`'s window and frame.
///
/// A [`Desk`] with its reserves on a window of the default config, at
/// the owner's panel's size and scale, after its first (FULL) frame. The
/// frame is the phases' alone, with no renderer: Build to Props, then
/// publish.
pub struct PaintLoad {
    phases: Phases,
    delta: FrameDelta,
    tick: LatestTx<u64>,
    pulse: LatestTx<u64>,
    kind: PaintKind,
}

impl PaintLoad {
    /// The window and its first frame.
    ///
    /// # Panics
    ///
    /// Never: the desk fits the default window.
    #[must_use]
    pub fn new(kind: PaintKind) -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(3024, 1964, 2.0);
        let (tick, tick_tx) = Latest::new(phases.changes(), 0_u64);
        let (pulse, pulse_tx) = Latest::new(phases.changes(), 0_u64);
        let mut lease = phases.lease();
        let root = lease.root();
        Desk::mount(&mut lease, root, &tick, &pulse, true).expect("the desk fits the window");
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            tick: tick_tx,
            pulse: pulse_tx,
            kind,
        }
    }

    /// Frame `k`; returns the segments it wrote, plus one when it showed
    /// something.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let full = match self.kind {
            PaintKind::Tick => {
                self.tick.store(k + 1);
                false
            }
            PaintKind::Equal => {
                self.pulse.store(k + 1);
                false
            }
            PaintKind::Full => true,
            PaintKind::TickFull => {
                self.tick.store(k + 1);
                true
            }
        };
        let frame = self.phases.frame(full, &mut self.delta);
        let written = self.delta.segments().len() as u64 + u64::from(frame.shown);
        self.delta.reset();
        written
    }

    /// What the window's painter did so far.
    pub fn paint_stats(&self) -> PaintStats {
        self.phases.paint_stats()
    }
}

/// Which FULL frame of a fresh window a [`FreshPaintLoad`] measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreshKind {
    /// `core/paint_first_full`: the window's first frame, FULL: every
    /// node's Paint runs, every chunk is written and its runs kept, the
    /// window's scratch and store grow to the desk, and its delta past the
    /// room an app window gives it.
    First,
    /// `core/paint_second_full`: its second frame, FULL with nothing
    /// written since the first: every segment replays from the store.
    Second,
}

/// `core/paint_first_full`'s and `core/paint_second_full`'s window and
/// frame.
///
/// One FULL frame of a fresh [`Desk`] window, made as [`PaintLoad::new`]
/// makes its own (the default config, the owner's panel's size and scale,
/// every node with its reserve).
///
/// [`Self::prepare`] makes the window and, for [`FreshKind::Second`],
/// runs its first frame; [`Self::frame`] runs the measured one. A caller
/// measures the frame alone, so each frame is its own interval.
pub struct FreshPaintLoad {
    kind: FreshKind,
    window: Option<FreshWindow>,
}

/// The room a kui-app window gives its delta for `config`, as
/// `kui_app::delta_capacity` gives it (this crate cannot call it): a
/// segment write and two runs a node, an order edit a node and a row
/// write a row, an index past every node and row, and a 64 KiB arena.
const fn app_delta_capacity(config: &Config) -> DeltaCapacity {
    DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: config.nodes,
        runs: 2 * config.nodes,
        edits: config.nodes + config.rows,
        ids: config.nodes + config.rows,
    }
}

/// A [`FreshPaintLoad`]'s window and its delta. The cells' writers are
/// held so the cells live as long as the window.
struct FreshWindow {
    phases: Phases,
    delta: FrameDelta,
    _tick: LatestTx<u64>,
    _pulse: LatestTx<u64>,
}

impl FreshPaintLoad {
    /// A load of `kind`, with no window yet.
    #[must_use]
    pub const fn new(kind: FreshKind) -> Self {
        Self { kind, window: None }
    }

    /// Drop the last window and make a fresh one: the desk mounted with
    /// its reserves and a delta with the room an app window gives its own
    /// ([`app_delta_capacity`]); for
    /// [`FreshKind::Second`], its first (FULL) frame run and the delta
    /// reset, as a window's second frame finds it.
    ///
    /// # Panics
    ///
    /// Never: the desk fits the default window.
    pub fn prepare(&mut self) {
        self.window = None;
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(3024, 1964, 2.0);
        let (tick, tick_tx) = Latest::new(phases.changes(), 0_u64);
        let (pulse, pulse_tx) = Latest::new(phases.changes(), 0_u64);
        let mut lease = phases.lease();
        let root = lease.root();
        Desk::mount(&mut lease, root, &tick, &pulse, true).expect("the desk fits the window");
        let mut delta = FrameDelta::with_capacity(app_delta_capacity(&Config::default()));
        if self.kind == FreshKind::Second {
            phases.frame(true, &mut delta);
            delta.reset();
        }
        self.window = Some(FreshWindow {
            phases,
            delta,
            _tick: tick_tx,
            _pulse: pulse_tx,
        });
    }

    /// The measured frame of the window [`Self::prepare`] made: FULL.
    /// Returns the segments it wrote, plus one when it showed something.
    /// The delta is left as the frame wrote it; the next
    /// [`Self::prepare`] drops it.
    ///
    /// # Panics
    ///
    /// When no window was prepared since the last frame.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        let window = self.window.as_mut().expect("a window prepared");
        let frame = window.phases.frame(true, &mut window.delta);
        window.delta.segments().len() as u64 + u64::from(frame.shown)
    }

    /// What the window's painter did so far.
    ///
    /// # Panics
    ///
    /// When no window was prepared.
    #[must_use]
    pub fn paint_stats(&self) -> PaintStats {
        self.window
            .as_ref()
            .expect("a window prepared")
            .phases
            .paint_stats()
    }
}

/// What a [`PaintWakeLoad`] window holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintWakeKind {
    /// `core/paint_wake_frame`: one node whose Paint asks for the next
    /// frame, drawing the same rect: each frame fires its wake, runs its
    /// Paint (the cutoff writes nothing) and stores the next.
    Frame,
    /// `core/paint_wake_128`: 128 such nodes, painted in one frame.
    Many,
    /// `core/paint_wake_sparse`: 128 `WAKES` nodes, one asking for the
    /// next frame and the rest pending an hour out: each frame's fire
    /// scans the due wake's block and skips the other (F-633).
    Sparse,
    /// `core/paint_wake_scroll`: a port scrolled a point a frame over 64
    /// `WAKES` children, none with a wake pending.
    Scroll,
    /// `core/paint_wake_scroll_pending`: the same, every child's wake
    /// pending an hour out: each scroll tests the 64 children's view.
    ScrollPending,
    /// `core/paint_scroll`: the same scroll over 64 children without
    /// `WAKES` (the scroll rows' control).
    ScrollPlain,
    /// `core/paint_wake_scroll_outside`: the scroll over 64 children with
    /// a wake pending an hour out, beside a group of 128 `WAKES` nodes
    /// pending an hour out outside the port: each scroll tests the 64
    /// children's view alone (F-630; the whole re-cull tested all 192).
    ScrollOutside,
    /// `core/paint_wake_resize_pending`: 128 `WAKES` nodes pending an hour
    /// out, 64 nodes each with a one-shot in flight (an hour long), and a
    /// label in a fixed box whose width alternates each frame: it resizes
    /// and nothing moves, nothing hides or shows (F-621).
    ResizePending,
    /// `core/paint_wake_move_all`: 128 `WAKES` nodes pending an hour out
    /// in one group, which its parent moves a point each frame: the moved
    /// node holds every pending wake (F-621).
    MoveAll,
}

/// The nodes of [`PaintWakeKind::Many`].
const WAKE_NODES: usize = 128;
/// The children of the scroll rows' port.
const WAKE_SCROLLED: usize = 64;
/// The scroll rows' sample period: the panel's refresh.
const WAKE_PERIOD_NS: u64 = 8_333_333;
/// [`PaintWakeKind::ResizePending`]'s nodes with a one-shot in flight.
const WAKE_ONESHOTS: usize = 64;

/// What a [`WakeTile`]'s Paint asks, decided at mount: the tile's Paint
/// runs inside the measured frames, so it reads one byte, not the row's
/// kind. (A match over the eight kinds, with two more checks a frame in
/// [`PaintWakeLoad::frame`], cost `core/paint_wake_frame` 12 instructions
/// a frame on the same product, F-621.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TileAsk {
    /// The next frame: [`PaintWakeKind::Frame`] and
    /// [`PaintWakeKind::Many`]'s tiles, and the sparse row's first.
    NextFrame,
    /// An hour out: the rows whose wakes stay pending.
    Hour,
    /// Nothing: the scroll rows with none pending.
    Nothing,
}

impl TileAsk {
    /// The ask of `kind`'s tile; `first`, the first tile mounted.
    const fn of(kind: PaintWakeKind, first: bool) -> Self {
        match kind {
            PaintWakeKind::Frame | PaintWakeKind::Many => Self::NextFrame,
            PaintWakeKind::Sparse if first => Self::NextFrame,
            PaintWakeKind::Sparse
            | PaintWakeKind::ScrollPending
            | PaintWakeKind::ScrollOutside
            | PaintWakeKind::ResizePending
            | PaintWakeKind::MoveAll => Self::Hour,
            PaintWakeKind::Scroll | PaintWakeKind::ScrollPlain => Self::Nothing,
        }
    }
}

/// A tile of a [`PaintWakeLoad`]: a fixed rect, and its ask.
struct WakeTile {
    ask: TileAsk,
}

impl Body for WakeTile {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0, 12.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        match self.ask {
            TileAsk::NextFrame => cx.repaint_next_frame(),
            TileAsk::Hour => {
                cx.repaint_at(cx.sample_time() + std::time::Duration::from_hours(1));
            }
            TileAsk::Nothing => {}
        }
        cx.fill_rect([0.0, 0.0, 40.0, 12.0], Fill::slot(2));
    }
}

/// The scroll rows' port: 400 × 300 points, its children in a column 16
/// points apart, scrolled by `y` in Props.
struct WakePort {
    y: f32,
}

impl Body for WakePort {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(at) = child {
            let _ = cx.measure(at, cx.constraints());
            child = cx.next_sibling(at);
        }
        Size::new(400.0, 300.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut y = 0.0;
        while let Some(at) = child {
            cx.place(at, 0.0, y);
            y += 16.0;
            child = cx.next_sibling(at);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_child_offset(0.0, -self.y);
        if let Some(row) = cx.row(0) {
            let mut local = RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -self.y);
            local.params = [0.0, 0.0, 400.0, 300.0];
            cx.delta().write_row(row, local);
        }
    }
}

/// [`PaintWakeKind::ResizePending`]'s label: its width alternates
/// between 40 and 41 points with `wide`.
struct WakeLabel {
    wide: bool,
}

impl Body for WakeLabel {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0 + f32::from(u8::from(self.wide)), 12.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let width = 40.0 + f32::from(u8::from(self.wide));
        cx.fill_rect([0.0, 0.0, width, 12.0], Fill::slot(2));
    }
}

/// The label's box: 80 × 16 points whatever its child measures, so the
/// label's resize stops there.
struct WakeBox;

impl Body for WakeBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            let _ = cx.measure(child, Constraints::loose(Size::new(80.0, 16.0)));
        }
        Size::new(80.0, 16.0)
    }
}

/// [`PaintWakeKind::MoveAll`]'s parent: it places its child, the group of
/// tiles, at (`x`, 0).
struct WakeShift {
    x: f32,
}

impl Body for WakeShift {
    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, self.x, 0.0);
        }
    }
}

/// [`PaintWakeKind::MoveAll`]'s group: the default layout, its tiles at
/// its origin.
struct WakeGroup;

impl Body for WakeGroup {}

/// A [`PaintWakeKind::ResizePending`] node whose Props reads its one-shot.
struct WakeShot;

impl Body for WakeShot {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        std::hint::black_box(cx.anim_value(0));
    }
}

/// The node a [`PaintWakeLoad`]'s frame changes before its phases run.
/// One field for the three, so a row that drives none (the Paint-only
/// rows) reads one discriminant a frame, as before F-621's rows.
#[derive(Debug, Clone, Copy)]
enum WakeDriven {
    /// The scroll rows' port: its scroll moves a point.
    Port(NodeId),
    /// [`PaintWakeKind::ResizePending`]'s label: its width alternates.
    Label(NodeId),
    /// [`PaintWakeKind::MoveAll`]'s group's parent: it moves the group a
    /// point.
    Shift(NodeId),
}

/// `core/paint_wake_*`'s and `core/paint_scroll`'s window and frame.
///
/// A window of the default config at the owner's panel's size and scale,
/// after its first (FULL) frame, whose frames are sampled a refresh apart,
/// as a window's are: Paint wakes fire only in a sampled frame. The frame
/// is the phases' alone, with no renderer.
pub struct PaintWakeLoad {
    phases: Phases,
    delta: FrameDelta,
    start: Instant,
    /// The node each frame changes, if any.
    driven: Option<WakeDriven>,
}

impl PaintWakeLoad {
    /// The window and its first frame.
    ///
    /// # Panics
    ///
    /// Never: the nodes fit the default window.
    #[must_use]
    pub fn new(kind: PaintWakeKind) -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(3024, 1964, 2.0);
        let mut lease = phases.lease();
        let root = lease.root();
        let flags = if kind == PaintWakeKind::ScrollPlain {
            NodeFlags::NONE
        } else {
            NodeFlags::WAKES
        };
        let tile = MountSpec {
            flags,
            ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        };
        let (parent, tiles, mut driven) = match kind {
            PaintWakeKind::Frame => (root, 1, None),
            PaintWakeKind::MoveAll => {
                let at = lease
                    .mount(
                        Some(root),
                        At::End,
                        MountSpec::new(NodeKind::new(6)),
                        WakeShift { x: 0.0 },
                    )
                    .expect("the shift fits the window");
                let group = lease
                    .mount(
                        Some(at),
                        At::End,
                        MountSpec::new(NodeKind::new(7)),
                        WakeGroup,
                    )
                    .expect("the group fits the window");
                (group, WAKE_NODES, Some(WakeDriven::Shift(at)))
            }
            PaintWakeKind::Many | PaintWakeKind::Sparse | PaintWakeKind::ResizePending => {
                (root, WAKE_NODES, None)
            }
            PaintWakeKind::Scroll
            | PaintWakeKind::ScrollPending
            | PaintWakeKind::ScrollPlain
            | PaintWakeKind::ScrollOutside => {
                let spec = MountSpec {
                    rows: 1,
                    ..MountSpec::new(NodeKind::new(2))
                        .segment(SegmentSpec {
                            overlay: false,
                            root: true,
                        })
                        .child_row(0)
                };
                let port = lease
                    .mount(Some(root), At::End, spec, WakePort { y: 0.0 })
                    .expect("the port fits the window");
                (port, WAKE_SCROLLED, Some(WakeDriven::Port(port)))
            }
        };
        for index in 0..tiles {
            let ask = TileAsk::of(kind, index == 0);
            lease
                .mount(Some(parent), At::End, tile, WakeTile { ask })
                .expect("the tiles fit the window");
        }
        if kind == PaintWakeKind::ScrollOutside {
            Self::mount_outside(&mut lease, root, tile);
        }
        if kind == PaintWakeKind::ResizePending {
            for _ in 0..WAKE_ONESHOTS {
                let shot = lease
                    .mount(
                        Some(root),
                        At::End,
                        MountSpec::new(NodeKind::new(3)),
                        WakeShot,
                    )
                    .expect("the shots fit the window");
                assert!(lease.retarget_track(
                    shot,
                    0,
                    Activity::Decorative,
                    0.0,
                    1.0,
                    std::time::Duration::from_hours(1),
                    Curve::Linear,
                ));
            }
            let in_box = lease
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(4)),
                    WakeBox,
                )
                .expect("the box fits the window");
            let label = MountSpec::new(NodeKind::new(5)).segment(SegmentSpec {
                overlay: false,
                root: true,
            });
            let label = lease
                .mount(Some(in_box), At::End, label, WakeLabel { wide: false })
                .expect("the label fits the window");
            driven = Some(WakeDriven::Label(label));
        }
        let start = Instant::now();
        let mut delta = FrameDelta::new();
        phases.frame_sampled(true, start, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            start,
            driven,
        }
    }

    /// [`PaintWakeKind::ScrollOutside`]'s wakes outside the port: a group
    /// under `root` of 128 `tile`s pending an hour out.
    fn mount_outside(lease: &mut Lease<'_>, root: NodeId, tile: MountSpec) {
        let group = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(7)),
                WakeGroup,
            )
            .expect("the group fits the window");
        for _ in 0..WAKE_NODES {
            let ask = TileAsk::Hour;
            lease
                .mount(Some(group), At::End, tile, WakeTile { ask })
                .expect("the tiles fit the window");
        }
    }

    /// Frame `k`, sampled `k + 1` refreshes after the first; returns the
    /// segments it wrote, plus one when it showed something. A scroll
    /// row's port moves a point, back and forth over 64; the move row's
    /// group moves a point, back and forth over 1.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        match self.driven {
            None => {}
            Some(WakeDriven::Port(port)) => {
                let mut lease = self.phases.lease();
                #[allow(clippy::cast_precision_loss)]
                let y = (k % 128).abs_diff(64) as f32;
                if let Some(body) = lease.body_mut::<WakePort>(port) {
                    body.y = y;
                }
                lease.dirty(port, LaneBits::from_bits(1 << PROPS));
            }
            Some(WakeDriven::Label(label)) => self.drive_label(label, k),
            Some(WakeDriven::Shift(shift)) => self.drive_shift(shift, k),
        }
        let at = self.start + std::time::Duration::from_nanos((k + 1) * WAKE_PERIOD_NS);
        let frame = self.phases.frame_sampled(false, at, &mut self.delta);
        let written = self.delta.segments().len() as u64 + u64::from(frame.shown);
        self.delta.reset();
        written
    }

    /// Frame `k`'s change of [`PaintWakeKind::ResizePending`]'s label: its
    /// width alternates. Out of line, as [`Self::drive_shift`] is: inlined,
    /// the three changes' dirty calls merge into one that takes the lane
    /// as a value, which the scroll rows' port then pays too (F-621).
    #[inline(never)]
    fn drive_label(&mut self, label: NodeId, k: u64) {
        let mut lease = self.phases.lease();
        if let Some(body) = lease.body_mut::<WakeLabel>(label) {
            body.wide = k.is_multiple_of(2);
        }
        lease.dirty(label, LaneBits::from_bits(1 << MEASURE));
    }

    /// Frame `k`'s change of [`PaintWakeKind::MoveAll`]'s shift: it moves
    /// the group a point. Out of line ([`Self::drive_label`]).
    #[inline(never)]
    fn drive_shift(&mut self, shift: NodeId, k: u64) {
        let mut lease = self.phases.lease();
        if let Some(body) = lease.body_mut::<WakeShift>(shift) {
            body.x = if k.is_multiple_of(2) { 1.0 } else { 0.0 };
        }
        lease.dirty(shift, LaneBits::from_bits(1 << PLACE));
    }

    /// The window's lane visits so far.
    #[must_use]
    pub const fn visits(&self) -> Visits {
        self.phases.visits()
    }

    /// The window's wake counts so far.
    #[must_use]
    pub fn wake_stats(&self) -> WakeStats {
        self.phases.wake_stats()
    }
}

/// `core/paint_text`'s labels (300 labels, 10% changing each frame).
const PAINT_TEXT_LABELS: usize = 300;
/// Every tenth label cycles through [`PRICES`] warm strings.
const PAINT_TEXT_CHANGE_EVERY: usize = 10;

/// One label of `core/paint_text`: measures and paints its text through
/// `PaintCx::text`.
struct PaintTextLabel {
    index: u32,
    style: StyleId,
    tick: Option<StateId<Tick>>,
}

impl Body for PaintTextLabel {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = match self.tick {
            Some(tick) => {
                let cents = *rd.local(&rd.state(tick).cents) + u64::from(self.index);
                cx.text_args(
                    format_args!("{}.{:02}", cents / 100, cents % 100),
                    self.style,
                )
            }
            None => cx.text_args(format_args!("SYM {:03}", self.index), self.style),
        };
        size.size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let paint = Fill::slot(1);
        match self.tick {
            Some(tick) => {
                let cents = *rd.local(&rd.state(tick).cents) + u64::from(self.index);
                cx.text(
                    [0.0, 0.0],
                    format_args!("{}.{:02}", cents / 100, cents % 100),
                    self.style,
                    Align2::LEFT_TOP,
                    paint,
                );
            }
            None => {
                cx.text(
                    [0.0, 0.0],
                    format_args!("SYM {:03}", self.index),
                    self.style,
                    Align2::LEFT_TOP,
                    paint,
                );
            }
        }
    }
}

/// `core/paint_text`'s window and frame (S7b3).
///
/// 300 labels under a column, 10% (30 labels) cycling through warm
/// tabular-digit strings every frame so steady frames exercise `PaintCx::text`,
/// `LocalSlots` hits, glyph-run recording, and delta publication with zero
/// shapes and zero allocations.
pub struct PaintTextLoad {
    phases: Phases,
    delta: FrameDelta,
    tick: StateId<Tick>,
}

impl PaintTextLoad {
    /// The window, with text in `fonts`, after its first FULL frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>) -> Self {
        let mut styles = DeclaredStyles::new();
        let style = styles.declare(
            &TextStyle::default()
                .font_size(13.0)
                .max_lines(1)
                .shaping(kui_text::TextShaping::Numeric),
        );
        let config = Config {
            nodes: 2 + PAINT_TEXT_LABELS,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 1.0);
        let col_spec = MountSpec::new(NodeKind::new(1));
        let label_spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(16),
            ..col_spec.segment(SegmentSpec::default())
        };
        let tick = {
            let mut lease = phases.lease();
            let tick = lease.insert_state(|cx| Tick {
                cents: cx.local(10_000),
            });
            let root = lease.root();
            let column = lease
                .mount(Some(root), At::End, col_spec, Flex::column())
                .expect("a mount");
            for index in 0..PAINT_TEXT_LABELS {
                let label = PaintTextLabel {
                    index: index as u32,
                    style,
                    tick: index
                        .is_multiple_of(PAINT_TEXT_CHANGE_EVERY)
                        .then_some(tick),
                };
                lease
                    .mount(Some(column), At::End, label_spec, label)
                    .expect("a mount");
            }
            tick
        };
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 256 << 10,
            segments: 512,
            runs: 512,
            edits: 64,
            ids: 512,
        });
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            tick,
        }
    }

    /// Frame `k`; returns the segments it wrote, plus one when it showed
    /// something.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let cents = 10_000 + k % PRICES;
        self.phases
            .lease()
            .update(self.tick, |state, marks| state.cents.set(marks, cents));
        let frame = self.phases.frame(false, &mut self.delta);
        let written = self.delta.segments().len() as u64 + u64::from(frame.shown);
        self.delta.reset();
        written
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// Cumulative glyph slot stats.
    #[must_use]
    pub fn slot_stats(&self) -> Option<SlotStats> {
        self.phases.slot_stats()
    }

    /// The shapes the window's engine has made, and its evictions.
    ///
    /// # Panics
    ///
    /// Never: the window has text.
    pub fn shapes(&mut self) -> (u64, u64) {
        let engine = self.phases.text_mut().expect("a window with text");
        (engine.shape_invocations(), engine.evictions())
    }
}

/// Numeric table cells in `core/chain_tick` (1,000 fixed-column numeric cells,
/// ~6,000 glyphs total).
const CHAIN_CELLS: usize = 1_000;

/// The 2 ms sleeps [`ChainTickLoad::new`] waits for its numeric table, at
/// most: kui-text's worker-wait backstop (F-419), about 10 minutes awake.
const CHAIN_TABLE_TICKS: u32 = 300_000;

/// Which arm of `core/chain_tick` runs each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainTickArm {
    /// 10% (100 cells) tick to brand-new prices each frame.
    Pct10,
    /// 100% (1,000 cells) tick to brand-new prices each frame.
    Pct100,
    /// Values tick within sub-cent noise so `Memo<NumBuf>` backdates
    /// and neither Measure nor Paint runs.
    SubPrecision,
}

crate::state! {
    /// One numeric cell's state: raw `f64` value and its `Memo<NumBuf>`
    /// rounded to two decimal places.
    struct ChainCellState {
        price: Local<f64>,
        shown: Memo<NumBuf>,
    }
}

fn format_chain_price(rd: &Rd<'_, lane::Memo>, st: StateId<ChainCellState>) -> NumBuf {
    Num::fixed(*rd.local(&rd.state(st).price), 2).format()
}

/// Fixed-column numeric cell painting through `PaintCx::numeric`.
struct ChainCell {
    state: StateId<ChainCellState>,
    style: StyleId,
}

impl Body for ChainCell {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(64.0, 20.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let shown = *rd.memo(&rd.state(self.state).shown);
        cx.numeric(
            [64.0, 10.0],
            Num::from_buf(shown),
            self.style,
            Align2::RIGHT_CENTER,
            Fill::slot(1),
        );
    }
}

/// `core/chain_tick`'s window and frame (S7b4).
///
/// 1,000 fixed-column numeric cells (~6,000 glyphs) painted via
/// `PaintCx::numeric` on TL4's `NumericFace` table with `Memo<NumBuf>`
/// backdating for sub-precision ticks.
pub struct ChainTickLoad {
    phases: Phases,
    delta: FrameDelta,
    arm: ChainTickArm,
    cells: Vec<StateId<ChainCellState>>,
}

impl ChainTickLoad {
    /// Build the 1,000-cell numeric table with `fonts`, wait for the numeric
    /// table to land, warm all digit slots, and run its initial FULL frame.
    ///
    /// # Panics
    ///
    /// Never: the table holds its nodes and the bundled font's numeric proof
    /// lands cleanly.
    #[must_use]
    pub fn new(arm: ChainTickArm, fonts: Arc<FontLibrary>) -> Self {
        let mut styles = DeclaredStyles::new();
        let style = styles.declare(
            &TextStyle::default()
                .font_size(13.0)
                .max_lines(1)
                .shaping(kui_text::TextShaping::Numeric),
        );
        let config = Config {
            nodes: 2 + CHAIN_CELLS,
            cells: 4 + CHAIN_CELLS * 2,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 2.0);
        // Wait for TL4's background worker to publish `style`'s NumericFace so
        // steady frames measure the table fast path (0 shapes, 0 allocs).
        // Counted in sleeps, not wall time, so a `SIGSTOP` quiet fence that
        // freezes the process never fails it (F-513): the budget is F-419's
        // backstop for a worker that has not started, about 10 minutes
        // awake, since product code reads none of its worker probes.
        {
            let engine = phases.text_mut().expect("window has text");
            let mut ticks = 0_u32;
            while engine.numeric(style).is_none() {
                engine.drain_numeric();
                ticks += 1;
                assert!(
                    ticks < CHAIN_TABLE_TICKS,
                    "numeric table did not land for ChainTickLoad"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let col_spec = MountSpec::new(NodeKind::new(1));
        let cell_spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(16),
            ..col_spec.segment(SegmentSpec::default())
        };
        let mut cells = Vec::with_capacity(CHAIN_CELLS);
        {
            let mut lease = phases.lease();
            let root = lease.root();
            let column = lease
                .mount(Some(root), At::End, col_spec, Flex::column())
                .expect("column mount");
            for index in 0..CHAIN_CELLS {
                // Seed initial values across all ten digits so glyph slots are
                // warm before measured frames start.
                let base = 100.0 + (index as f64) * 0.11;
                let state = lease.insert_state(|cx| ChainCellState {
                    price: cx.local(base),
                    shown: cx.memo(format_chain_price),
                });
                cells.push(state);
                lease
                    .mount(Some(column), At::End, cell_spec, ChainCell { state, style })
                    .expect("cell mount");
            }
        }
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 512 << 10,
            segments: 2048,
            runs: 2048,
            edits: 64,
            ids: 2048,
        });
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            arm,
            cells,
        }
    }

    /// Run frame `k`; returns segments written plus one when the frame showed.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let step = match self.arm {
            ChainTickArm::Pct10 => 10,
            ChainTickArm::Pct100 | ChainTickArm::SubPrecision => 1,
        };
        {
            let mut lease = self.phases.lease();
            for (index, &cell) in self.cells.iter().enumerate().step_by(step) {
                let value = match self.arm {
                    ChainTickArm::SubPrecision => {
                        let base = 100.0 + (index as f64) * 0.11;
                        // Stay strictly inside the same cent so `Memo<NumBuf>`
                        // backdates every cell.
                        base + ((k % 4) as f64) * 0.0005
                    }
                    ChainTickArm::Pct10 | ChainTickArm::Pct100 => {
                        // Brand-new cent value every tick, keeping 6-char
                        // width (`100.00`..`999.99`).
                        100.0 + ((index as u64 * 17 + k + 1) % 89_900) as f64 * 0.01
                    }
                };
                lease.update(cell, |state, marks| state.price.set(marks, value));
            }
        }
        let frame = self.phases.frame(false, &mut self.delta);
        let written = self.delta.segments().len() as u64 + u64::from(frame.shown);
        self.delta.reset();
        written
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// Cumulative glyph slot stats.
    #[must_use]
    pub fn slot_stats(&self) -> Option<SlotStats> {
        self.phases.slot_stats()
    }

    /// Cumulative shapes and cache evictions.
    ///
    /// # Panics
    ///
    /// Never: the window has text.
    pub fn shapes(&mut self) -> (u64, u64) {
        let engine = self.phases.text_mut().expect("window has text");
        (engine.shape_invocations(), engine.evictions())
    }
}

/// The width of a `core/chain_tick_locale` cell's column, in points: a
/// money figure of six digits, its marks and its currency fit in it.
const CHAIN_FIGURE_WIDTH: f32 = 96.0;

crate::state! {
    /// One money cell's state in `core/chain_tick_locale`: its price in
    /// cents, the window's locale, and the price's figure in that locale.
    struct ChainFigureState {
        cents: Local<i64>,
        locale: Local<Arc<Locale>>,
        shown: Memo<Figure>,
    }
}

fn format_chain_figure(rd: &Rd<'_, lane::Memo>, st: StateId<ChainFigureState>) -> Figure {
    let state = rd.state(st);
    let locale = rd.local(&state.locale);
    Fmt::money(
        Fixed::new(*rd.local(&state.cents), 2),
        Currency::code(*b"EUR"),
    )
    .figure(locale)
}

/// A fixed-column money cell drawn through the figure verb
/// ([`PaintCx::figure`]); its column is fixed, so, as [`ChainCell`], it
/// measures nothing.
struct ChainFigureCell {
    state: StateId<ChainFigureState>,
    style: StyleId,
}

impl Body for ChainFigureCell {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(CHAIN_FIGURE_WIDTH, 20.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let shown = *rd.memo(&rd.state(self.state).shown);
        cx.figure(
            [CHAIN_FIGURE_WIDTH, 10.0],
            &shown,
            self.style,
            Align2::RIGHT_CENTER,
            Fill::slot(1),
        );
    }
}

/// `core/chain_tick_locale`'s window and frame: [`ChainTickLoad`]'s 1,000
/// cells as money in a locale's figures, every price a new cent each frame
/// (the `pct100` arm's ticks).
///
/// Each cell is a `Memo<Figure>` of its cents, drawn through the figure
/// verb: its body from the numeric table, its currency from the window's
/// affix cache, in one glyph run. Read beside `core/chain_tick_pct100`, the
/// same fixed cells in ASCII through [`PaintCx::numeric`], neither
/// measured again: what a locale's figure adds per placed glyph, and the
/// `Memo<Figure>` beside `Memo<NumBuf>`.
pub struct ChainFigureLoad {
    phases: Phases,
    delta: FrameDelta,
    cells: Vec<StateId<ChainFigureState>>,
    runs: u64,
}

impl ChainFigureLoad {
    /// Build the 1,000 money cells in `locale` with `fonts`, wait for the
    /// numeric table to land, and run the first FULL frame.
    ///
    /// The prices, `100.00` to `998.99`, are written in the table's
    /// alphabet in a locale such as en_DE, whose money joins no mark: a
    /// locale whose figures hold one (fr's grouping space) draws through
    /// the shaper until the mark's proof lands, which nothing here waits
    /// for.
    ///
    /// # Panics
    ///
    /// When the table does not land within the worker's backstop (kui-text's
    /// F-419 budget, counted in sleeps).
    #[must_use]
    pub fn new(locale: Arc<Locale>, fonts: Arc<FontLibrary>) -> Self {
        let mut styles = DeclaredStyles::new();
        let style = styles.declare(
            &TextStyle::default()
                .font_size(13.0)
                .max_lines(1)
                .shaping(TextShaping::Numeric),
        );
        let config = Config {
            nodes: 2 + CHAIN_CELLS,
            cells: 4 + CHAIN_CELLS * 4,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 2.0);
        // As `ChainTickLoad::new` waits, in sleeps (F-513).
        {
            let engine = phases.text_mut().expect("window has text");
            let mut ticks = 0_u32;
            while engine.numeric(style).is_none() {
                engine.drain_numeric();
                ticks += 1;
                assert!(
                    ticks < CHAIN_TABLE_TICKS,
                    "numeric table did not land for ChainFigureLoad"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let col_spec = MountSpec::new(NodeKind::new(1));
        let cell_spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(16),
            ..col_spec.segment(SegmentSpec::default())
        };
        let mut cells = Vec::with_capacity(CHAIN_CELLS);
        {
            let mut lease = phases.lease();
            let root = lease.root();
            let column = lease
                .mount(Some(root), At::End, col_spec, Flex::column())
                .expect("column mount");
            for index in 0..CHAIN_CELLS {
                let state = lease.insert_state(|cx| ChainFigureState {
                    cents: cx.local(chain_cents(index, 0)),
                    locale: cx.local(Arc::clone(&locale)),
                    shown: cx.memo(format_chain_figure),
                });
                cells.push(state);
                lease
                    .mount(
                        Some(column),
                        At::End,
                        cell_spec,
                        ChainFigureCell { state, style },
                    )
                    .expect("cell mount");
            }
        }
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 512 << 10,
            segments: 2048,
            runs: 2048,
            edits: 64,
            ids: 2048,
        });
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            cells,
            runs: 0,
        }
    }

    /// Run frame `k`: every price moves to a new cent. Returns segments
    /// written plus one when the frame showed.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        {
            let mut lease = self.phases.lease();
            for (index, &cell) in self.cells.iter().enumerate() {
                let cents = chain_cents(index, k + 1);
                lease.update(cell, |state, marks| state.cents.set(marks, cents));
            }
        }
        let frame = self.phases.frame(false, &mut self.delta);
        let written = self.delta.segments().len() as u64 + u64::from(frame.shown);
        self.runs = self.delta.runs().len() as u64;
        self.delta.reset();
        written
    }

    /// The glyph runs the last frame wrote.
    #[must_use]
    pub const fn runs(&self) -> u64 {
        self.runs
    }

    /// The window (tests).
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// Cumulative glyph slot stats.
    #[must_use]
    pub fn slot_stats(&self) -> Option<SlotStats> {
        self.phases.slot_stats()
    }

    /// Cumulative shapes and cache evictions.
    ///
    /// # Panics
    ///
    /// Never: the window has text.
    pub fn shapes(&mut self) -> (u64, u64) {
        let engine = self.phases.text_mut().expect("window has text");
        (engine.shape_invocations(), engine.evictions())
    }
}

/// Cell `index`'s price in cents at tick `k`: `100.00` to `998.99`, a new
/// cent each tick, six digits wide (as `ChainTickLoad`'s ticking arms).
fn chain_cents(index: usize, k: u64) -> i64 {
    10_000 + ((index as u64 * 17 + k) % 89_900) as i64
}

/// Values per [`NumFormatLoad`] frame.
pub const NUM_FORMATS: usize = 1_000;

/// `core/num_format`'s frame: the number formatter alone (no window).
///
/// [`NUM_FORMATS`] numbers formatted through [`Num::format`]: values at
/// two decimals (seven in ten), grouped totals (one in ten),
/// signed percents (one in ten) and integer volumes (one in ten), each a
/// new value every frame.
pub struct NumFormatLoad {
    sum: u64,
}

impl NumFormatLoad {
    /// The load.
    #[must_use]
    pub const fn new() -> Self {
        Self { sum: 0 }
    }

    /// Frame `k`: format every value; returns the bytes written.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let mut bytes = 0_u64;
        for i in 0..NUM_FORMATS as u64 {
            let step = (i * 17 + k) % 89_900;
            let num = match i % 10 {
                0 => Num::fixed(1_234_567.0 + step as f64 * 101.25, 2).grouped(),
                1 => Num::signed_percent(step as f64 * 0.001 - 44.9, 2),
                2 => Num::int(step as i64 * 1_009 - 45_000_000),
                _ => Num::fixed(100.0 + step as f64 * 0.01, 2),
            };
            bytes += num.format().len() as u64;
        }
        self.sum = self.sum.wrapping_add(bytes);
        bytes
    }
}

impl Default for NumFormatLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// The first slot and the count a [`PaletteLoad`] frame writes: one range
/// of 105 entries from slot 1, kui-widgets' scheme switch (both ambient
/// blocks).
pub const PALETTE_WRITE: (u16, usize) = (1, 105);

/// `core/palette_equal`'s window and frame: an equal palette write.
///
/// A scheme switch that writes the palette entries the window already
/// holds (two schemes whose chrome is the same colours), then the frame.
/// A window of the default config with no node, so the frame is the
/// palette's alone.
pub struct PaletteLoad {
    phases: Phases,
    delta: FrameDelta,
    entries: Vec<PaletteEntry>,
}

impl PaletteLoad {
    /// The window, its palette written, and its first (FULL) frame.
    ///
    /// # Panics
    ///
    /// Never: the slots fit the palette.
    #[must_use]
    pub fn new() -> Self {
        let mut load = Self {
            phases: Phases::new(Config::default(), || {}, ()),
            delta: FrameDelta::new(),
            entries: (0..PALETTE_WRITE.1 as u8)
                .map(|i| PaletteEntry::from_color(Color::rgba(i, 255 - i, i / 2, 255)))
                .collect(),
        };
        load.write();
        load.phases.frame(true, &mut load.delta);
        load.delta.reset();
        load
    }

    fn write(&mut self) {
        self.phases
            .lease()
            .set_palette(PALETTE_WRITE.0, &self.entries)
            .expect("the slots fit the palette");
    }

    /// Frame `k`: the equal write, then the frame; returns the palette
    /// writes it published, plus one when it showed something.
    #[inline]
    pub fn frame(&mut self, _k: u64) -> u64 {
        self.write();
        let frame = self.phases.frame(false, &mut self.delta);
        let written = self.delta.palette_writes().len() as u64 + u64::from(frame.shown);
        self.delta.reset();
        written
    }
}

impl Default for PaletteLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// Labels per [`CaretLoad`] frame.
pub const CARET_LABELS: usize = 100;

/// `core/caret_stops`'s texts and frame: caret stops of shaped labels.
///
/// [`CARET_LABELS`] one-line ASCII labels (a field's text, 50 to 60
/// characters) shaped once in IBM Plex Sans, and per frame each label's
/// caret stops read from its shape ([`kui_text::ShapedText::caret_stops`],
/// what a field does on each edit): the paragraph-separator guard over the
/// text, and its byte map per grapheme. No shape and no allocation per
/// frame.
pub struct CaretLoad {
    shaped: Vec<(String, Arc<kui_text::ShapedText>)>,
    stops: Vec<f32>,
    bytes: Vec<u32>,
}

impl CaretLoad {
    /// Shape every label with `fonts`.
    #[must_use]
    pub fn new(fonts: &FontLibrary) -> Self {
        let mut engine = kui_text::TextEngine::new(fonts);
        let style = TextStyle::default().font_size(13.0).single_line();
        let shaped = (0..CARET_LABELS)
            .map(|i| {
                let text = format!(
                    "Scene {i:04} filmed: {} x WIDE @ {}.{:02} (STUDIO, early cut)",
                    100 + i * 7,
                    180 + i % 20,
                    i * 13 % 100
                );
                let shape = Arc::clone(engine.shape_style(&text, &style, None, 2.0));
                (text, shape)
            })
            .collect();
        Self {
            shaped,
            stops: Vec::with_capacity(128),
            bytes: Vec::with_capacity(128),
        }
    }

    /// One frame: every label's caret stops; returns the stops read.
    #[inline]
    pub fn frame(&mut self, _k: u64) -> u64 {
        let mut stops = 0_u64;
        for (text, shape) in &self.shaped {
            shape.caret_stops(text, &mut self.stops, &mut self.bytes);
            stops += self.stops.len() as u64;
        }
        stops
    }
}

/// Hidden one-shot nodes under the hidden pane in [`HiddenOneshotLoad`].
pub const HIDDEN_ONESHOTS: usize = 64;

/// [`HiddenOneshotLoad`]'s pane gate: measures and places its children while
/// `show` is `true`, and skips measuring them once `show` turns `false`
/// (F-622/F-627).
struct HiddenGate {
    show: bool,
}

impl Body for HiddenGate {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show {
            let mut cur = cx.first_child();
            while let Some(child) = cur {
                let _ = cx.measure(child, Constraints::loose(Size::new(80.0, 16.0)));
                cur = cx.next_sibling(child);
            }
        }
        Size::new(80.0, 16.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if self.show {
            let mut cur = cx.first_child();
            while let Some(child) = cur {
                cx.place(child, 0.0, 0.0);
                cur = cx.next_sibling(child);
            }
        }
    }
}

/// One node under [`HiddenGate`] whose `Props` reads its one-shot and writes
/// its opacity row (mirroring a hidden fill-flash or fade control).
struct HiddenShot;

impl Body for HiddenShot {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(80.0, 16.0)
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if let Some(op) = cx.anim_value(0)
            && let Some(row0) = cx.row(0)
        {
            let mut row = RowLocal::new(None, RowKind::Affine);
            row.opacity = op;
            cx.delta().write_row(row0, row);
        }
    }
}

/// The visible sibling node driving frames in [`HiddenOneshotLoad`]: writes
/// its own opacity row each frame so the frame runs for another reason while
/// the hidden pane's one-shots remain live.
struct HiddenPacer {
    opacity: f32,
}

impl Body for HiddenPacer {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(80.0, 16.0)
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if let Some(row0) = cx.row(0) {
            let mut row = RowLocal::new(None, RowKind::Affine);
            row.opacity = self.opacity;
            cx.delta().write_row(row0, row);
        }
    }
}

/// `core/oneshot_hidden_64`'s window and frame (F-627).
///
/// [`HIDDEN_ONESHOTS`] nodes with one-hour in-flight one-shot animations live
/// under a pane hidden by its `Measure`, beside one visible sibling node whose
/// `Props` runs every frame. Each frame samples a refresh later and reports
/// how many prop rows were written.
pub struct HiddenOneshotLoad {
    phases: Phases,
    delta: FrameDelta,
    start: Instant,
    pacer: NodeId,
}

impl HiddenOneshotLoad {
    /// Mount the pane and pacer, start all [`HIDDEN_ONESHOTS`] one-shots while
    /// visible, then hide the pane so every one-shot is live and hidden.
    ///
    /// # Panics
    ///
    /// Never: the nodes fit the default window.
    #[must_use]
    pub fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(3024, 1964, 2.0);
        let (gate, pacer) = {
            let mut lease = phases.lease();
            let root = lease.root();
            let gate = lease
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(1)),
                    HiddenGate { show: true },
                )
                .expect("the gate fits the window");
            let shot_spec = MountSpec {
                rows: 1,
                ..MountSpec::new(NodeKind::new(2))
            };
            for _ in 0..HIDDEN_ONESHOTS {
                let shot = lease
                    .mount(Some(gate), At::End, shot_spec, HiddenShot)
                    .expect("the shots fit the window");
                assert!(lease.retarget_track(
                    shot,
                    0,
                    Activity::Decorative,
                    0.0,
                    1.0,
                    std::time::Duration::from_hours(1),
                    Curve::Linear,
                ));
            }
            let pacer_spec = MountSpec {
                rows: 1,
                ..MountSpec::new(NodeKind::new(3))
            };
            let pacer = lease
                .mount(
                    Some(root),
                    At::End,
                    pacer_spec,
                    HiddenPacer { opacity: 1.0 },
                )
                .expect("the pacer fits the window");
            (gate, pacer)
        };
        let start = Instant::now();
        let mut delta = FrameDelta::new();
        phases.frame_sampled(true, start, &mut delta);
        delta.reset();
        {
            let mut lease = phases.lease();
            lease.body_mut::<HiddenGate>(gate).expect("the gate").show = false;
            lease.dirty(gate, LaneBits::from_bits(1 << MEASURE));
        }
        let hide_at = start + std::time::Duration::from_nanos(WAKE_PERIOD_NS);
        phases.frame_sampled(false, hide_at, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            start: hide_at,
            pacer,
        }
    }

    /// Frame `k`: dirties the visible pacer's `Props` and runs a sampled frame
    /// while all [`HIDDEN_ONESHOTS`] one-shots stay hidden; returns the prop
    /// rows written plus one when the frame showed.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        {
            let mut lease = self.phases.lease();
            if let Some(body) = lease.body_mut::<HiddenPacer>(self.pacer) {
                body.opacity = if k.is_multiple_of(2) { 0.5 } else { 1.0 };
            }
            lease.dirty(self.pacer, LaneBits::from_bits(1 << PROPS));
        }
        let at = self.start + std::time::Duration::from_nanos((k + 1) * WAKE_PERIOD_NS);
        let frame = self.phases.frame_sampled(false, at, &mut self.delta);
        let written = self.delta.rows().len() as u64 + u64::from(frame.shown);
        self.delta.reset();
        written
    }

    /// The window's phases.
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The window's lane visits so far.
    #[must_use]
    pub const fn visits(&self) -> Visits {
        self.phases.visits()
    }
}

impl Default for HiddenOneshotLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// The loops of a [`LoopOutsideLoad`], outside what its frames change.
pub const LOOP_NODES: usize = 128;

/// What a [`LoopOutsideLoad`]'s frame changes beside its loops (F-631).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopOutsideKind {
    /// `core/loop_scroll_outside`: a port scrolled a point a frame over 64
    /// plain tiles, beside [`LOOP_NODES`] loops outside it: each scroll
    /// owes the loops' visibility sync.
    Scroll,
    /// `core/loop_move_outside`: a group of 64 plain tiles its parent
    /// moves a point a frame, beside [`LOOP_NODES`] loops outside it: each
    /// move owes the loops' visibility sync.
    Move,
    /// `core/loop_toggle`: the last of [`LOOP_NODES`] loops, cancelled and
    /// registered again by turns: a registration's upkeep, and the whole
    /// visibility sync it owes.
    Toggle,
    /// `core/loop_move_all`: the [`LOOP_NODES`] loops themselves under a
    /// group its parent moves a point a frame: every move re-tests every
    /// loop, the case a scoped visibility sync cannot shorten, so it bounds
    /// what the scoping costs where it cannot help.
    MoveAll,
}

/// A loop of a [`LoopOutsideLoad`]: a fixed rect whose Props reads its
/// loop.
struct LoopTile;

impl Body for LoopTile {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0, 12.0)
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        std::hint::black_box(cx.loop_value(0));
    }
}

/// The loops' spec: a triangle over an hour, in half steps, so a loop
/// draws once and then waits for its next step past every measured frame.
fn loop_spec() -> LoopSpec {
    LoopSpec::new(
        LoopWave::Triangle { from: 0.0, to: 1.0 },
        std::time::Duration::from_hours(1),
        PerceptualQuantum::Custom(0.5),
    )
}

/// The node a [`LoopOutsideLoad`]'s frame changes.
#[derive(Debug, Clone, Copy)]
enum LoopDriven {
    /// [`LoopOutsideKind::Scroll`]'s port.
    Port(NodeId),
    /// [`LoopOutsideKind::Move`]'s group's parent, or
    /// [`LoopOutsideKind::MoveAll`]'s loops' parent.
    Shift(NodeId),
    /// [`LoopOutsideKind::Toggle`]'s loop.
    Loop(NodeId),
}

/// `core/loop_scroll_outside`'s, `core/loop_move_outside`'s,
/// `core/loop_toggle`'s and `core/loop_move_all`'s window and frame
/// (F-631).
///
/// A window of the default config at the owner's panel's size and scale,
/// with [`LOOP_NODES`] looping animations registered on tiles two groups
/// below the root (below the moved node for the move-all row), all in view
/// and drawn in the first (FULL) frame, whose
/// frames are sampled a refresh apart. A loop's next step is past every
/// measured frame, so a warm frame runs no loop's Props.
pub struct LoopOutsideLoad {
    phases: Phases,
    delta: FrameDelta,
    start: Instant,
    driven: LoopDriven,
}

impl LoopOutsideLoad {
    /// The window and its first frame.
    ///
    /// # Panics
    ///
    /// Never: the nodes fit the default window.
    #[must_use]
    pub fn new(kind: LoopOutsideKind) -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(3024, 1964, 2.0);
        let start = Instant::now();
        let driven = Self::mount(&mut phases.lease(), kind, start);
        let mut delta = FrameDelta::new();
        phases.frame_sampled(true, start, &mut delta);
        delta.reset();
        Self {
            phases,
            delta,
            start,
            driven,
        }
    }

    /// Mount `kind`'s tree and register its loops anchored at `start`;
    /// returns the node its frames change.
    fn mount(lease: &mut Lease<'_>, kind: LoopOutsideKind, start: Instant) -> LoopDriven {
        let root = lease.root();
        let tile = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        let plain = |lease: &mut Lease<'_>, parent: NodeId| {
            for _ in 0..WAKE_SCROLLED {
                let ask = TileAsk::Nothing;
                lease
                    .mount(Some(parent), At::End, tile, WakeTile { ask })
                    .expect("the tiles fit the window");
            }
        };
        let driven = match kind {
            LoopOutsideKind::Scroll => {
                let spec = MountSpec {
                    rows: 1,
                    ..MountSpec::new(NodeKind::new(2))
                        .segment(SegmentSpec {
                            overlay: false,
                            root: true,
                        })
                        .child_row(0)
                };
                let port = lease
                    .mount(Some(root), At::End, spec, WakePort { y: 0.0 })
                    .expect("the port fits the window");
                plain(lease, port);
                Some(LoopDriven::Port(port))
            }
            LoopOutsideKind::Move => {
                let shift = lease
                    .mount(
                        Some(root),
                        At::End,
                        MountSpec::new(NodeKind::new(6)),
                        WakeShift { x: 0.0 },
                    )
                    .expect("the shift fits the window");
                let group = lease
                    .mount(
                        Some(shift),
                        At::End,
                        MountSpec::new(NodeKind::new(7)),
                        WakeGroup,
                    )
                    .expect("the group fits the window");
                plain(lease, group);
                Some(LoopDriven::Shift(shift))
            }
            LoopOutsideKind::Toggle | LoopOutsideKind::MoveAll => None,
        };
        // The move-all row's loops hang under the node its frames move.
        let mut group = root;
        let mut moved = None;
        if kind == LoopOutsideKind::MoveAll {
            group = lease
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(6)),
                    WakeShift { x: 0.0 },
                )
                .expect("the shift fits the window");
            moved = Some(LoopDriven::Shift(group));
        }
        for _ in 0..2 {
            group = lease
                .mount(
                    Some(group),
                    At::End,
                    MountSpec::new(NodeKind::new(7)),
                    WakeGroup,
                )
                .expect("the group fits the window");
        }
        let mut last = root;
        for _ in 0..LOOP_NODES {
            last = lease
                .mount(
                    Some(group),
                    At::End,
                    MountSpec::new(NodeKind::new(8)),
                    LoopTile,
                )
                .expect("the loops fit the window");
            assert!(lease.register_loop(last, 0, start, loop_spec()));
        }
        driven.or(moved).unwrap_or(LoopDriven::Loop(last))
    }

    /// Frame `k`, sampled `k + 1` refreshes after the first; returns the
    /// prop rows it wrote, plus one when it showed something. The scroll
    /// row's port moves a point, back and forth over 64; the move row's
    /// group a point, back and forth over 1; the toggle row's loop is
    /// cancelled on even frames and registered again on odd ones.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        {
            let mut lease = self.phases.lease();
            match self.driven {
                LoopDriven::Port(port) => {
                    #[allow(clippy::cast_precision_loss)]
                    let y = (k % 128).abs_diff(64) as f32;
                    if let Some(body) = lease.body_mut::<WakePort>(port) {
                        body.y = y;
                    }
                    lease.dirty(port, LaneBits::from_bits(1 << PROPS));
                }
                LoopDriven::Shift(shift) => {
                    if let Some(body) = lease.body_mut::<WakeShift>(shift) {
                        body.x = if k.is_multiple_of(2) { 1.0 } else { 0.0 };
                    }
                    lease.dirty(shift, LaneBits::from_bits(1 << PLACE));
                }
                LoopDriven::Loop(looper) => {
                    if k.is_multiple_of(2) {
                        lease.cancel_animation(looper, 0);
                    } else {
                        lease.register_loop(looper, 0, self.start, loop_spec());
                    }
                }
            }
        }
        let at = self.start + std::time::Duration::from_nanos((k + 1) * WAKE_PERIOD_NS);
        let frame = self.phases.frame_sampled(false, at, &mut self.delta);
        let written = self.delta.rows().len() as u64 + u64::from(frame.shown);
        self.delta.reset();
        written
    }

    /// The window's phases.
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The window's lane visits so far.
    #[must_use]
    pub const fn visits(&self) -> Visits {
        self.phases.visits()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, OnceLock};

    use kui_locale::Locale;
    use kui_locale::testing::fixture;
    use kui_text::FontLibrary;
    use kui_types::catalog::CatalogId;

    use super::{
        BURST, CHAIN_CELLS, CHARTS, CHUNKS, CellStore, CellStoreEqual, ChainFigureLoad,
        ChainTickArm, ChainTickLoad, DecoratedFrame, DecoratedTextLoad, EQUAL, FocusLoad,
        FocusScopesLoad, FocusTabsLoad, FreshKind, FreshPaintLoad, GRID_COLUMNS, GRID_ROWS,
        GridLoad, HIDDEN_ONESHOTS, HiddenOneshotLoad, HitLoad, ICONS, IconLoad,
        KeyRouteDeadlineLoad, KeyRouteLoad, KeyRouteUnfocusedLoad, LABELS, LOOP_NODES, LayoutLoad,
        LayoutStep, LoopOutsideKind, LoopOutsideLoad, NOTE_EVERY, NumericDecoratedLoad,
        PAINT_TEXT_CHANGE_EVERY, PAINT_TEXT_LABELS, PRICES, PaintKind, PaintLoad, PaintTextLoad,
        PaintWakeKind, PaintWakeLoad, RESIZE_JUMP, ReconcileLoad, RowsLoad, TICK_EVERY, TextLoad,
        TextStep, UnfocusedHomes, WAKE_NODES, WAKE_ONESHOTS, WAKE_SCROLLED, grid_lines,
        resize_width, strip_quads,
    };
    use kui_records::KindId;

    use crate::input::Point;
    use crate::node::{NodeFlags, NodeId};
    use crate::phase::{MEASURE, PAINT, PLACE, PROPS};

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

    /// `core/layout_text_paint_1k`'s window paints its 200 labels plain:
    /// per frame the prices run Measure and Paint and are written, a glyph
    /// run each and no line; the names paint again and equal what is
    /// stored; warm, nothing is shaped.
    #[test]
    fn a_plain_tick_frame_paints_the_labels_with_no_line() {
        let mut load = DecoratedTextLoad::plain(fonts());
        for k in 1..=PRICES {
            load.frame(k);
        }
        let prices = (LABELS / TICK_EVERY) as u64;
        let shapes = load.shapes();
        for k in 1..=6 {
            let before = load.phases().visits();
            let frame = load.frame_counted(k);
            let visits = load.phases().visits().since(before);
            assert_eq!(
                (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                (prices, 0, 2 * prices),
                "frame {k}: {visits:?}"
            );
            assert_eq!(
                frame,
                DecoratedFrame {
                    segments: prices,
                    runs: prices,
                    lines: 0,
                },
                "frame {k}"
            );
        }
        assert_eq!(load.shapes(), shapes, "warm: no shape");
    }

    /// `core/layout_text_decorated_1k`, warm: the hundred struck prices
    /// run Measure and Paint and are written, each its glyph run and one
    /// line record; the hundred underlined names run Paint and equal what
    /// is stored (their underline pieces first, cut at the descenders,
    /// then their glyphs). Nothing is shaped, no cut is made, and the
    /// store does not grow: no page, no chunk moved, no paint past its
    /// reserve, no scratch growth.
    #[test]
    fn a_decorated_tick_frame_strikes_the_prices_and_keeps_the_underlines() {
        let mut load = DecoratedTextLoad::new(fonts());
        for k in 1..=PRICES {
            load.frame(k);
        }
        let prices = (LABELS / TICK_EVERY) as u64;
        let shapes = load.shapes();
        let stats = load.phases().paint_stats();
        for k in 1..=6 {
            let before = load.phases().visits();
            let frame = load.frame_counted(k);
            let visits = load.phases().visits().since(before);
            assert_eq!(
                (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                (prices, 0, 2 * prices),
                "frame {k}: {visits:?}"
            );
            assert_eq!(
                frame,
                DecoratedFrame {
                    segments: prices,
                    runs: 2 * prices,
                    lines: prices,
                },
                "frame {k}"
            );
        }
        assert_eq!(load.shapes(), shapes, "warm: no shape, no cut");
        let after = load.phases().paint_stats();
        assert_eq!(
            (
                after.pages,
                after.chunk_moves,
                after.over_reserve,
                after.scratch_grows
            ),
            (
                stats.pages,
                stats.chunk_moves,
                stats.over_reserve,
                stats.scratch_grows
            )
        );
        let kinds: Vec<KindId> = (load.phases().stored_segment(load.display()))
            .expect("a painting node")
            .records
            .iter()
            .map(|(kind, _)| *kind)
            .collect();
        let pieces = kinds
            .iter()
            .take_while(|&&kind| kind == KindId::Line)
            .count();
        assert!(pieces >= 2, "the underline is cut: {kinds:?}");
        // Recorded a frame: a strike a price and each name's pieces, about
        // 100 x (1 + mean cuts) + 100.
        let recorded = load.recorded_lines();
        assert!(recorded >= prices + 2 * prices, "{recorded} line records");
        eprintln!(
            "core/layout_text_decorated_1k: {recorded} line records a frame, {:.2} underline pieces \
             a name",
            (recorded - prices) as f64 / prices as f64
        );
        assert!(
            kinds[pieces..].iter().all(|&kind| kind == KindId::Glyph),
            "{kinds:?}"
        );
    }

    /// `core/icons_1k`: each frame every icon runs Paint and is written,
    /// and nothing else runs. The glyphs keep their slots.
    #[test]
    fn an_icon_tick_frame_paints_and_writes_each_icon() {
        let fonts = FontLibrary::builder()
            .system_fonts(kui_text::SystemFonts::None)
            .font_data(kui_text::testing::PLEX_SANS)
            .default_family(kui_text::testing::PLEX_SANS_FAMILY)
            .icon_sets(&[&kui_text::testing::TEST_ICONS])
            .build();
        let mut load = IconLoad::new(Arc::new(fonts), CatalogId::TEST);
        for k in 1..6 {
            let before = load.phases().visits();
            assert_eq!(load.frame(k), ICONS as u64, "frame {k}");
            let visits = load.phases().visits().since(before);
            assert_eq!(
                (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                (0, 0, ICONS as u64),
                "frame {k}"
            );
        }
        let slots = load.phases().slot_stats().expect("a window with text");
        assert_eq!(slots.assigned, 15, "three icons in five sizes");
    }

    /// `core/numeric_decorated_1k` and its 2x twin, warm: the hundred
    /// amounts run Measure and Paint from their numeric table and are
    /// written, each its line records (a settled one's strike, an owed
    /// one's underline pieces, cut at its brackets and comma) and its
    /// glyph run; nothing else runs. Nothing is shaped, not even at amounts
    /// no frame showed before, and the store does not grow.
    #[test]
    fn a_numeric_decorated_tick_frame_draws_the_amounts_from_their_table() {
        for scale in [1.0, 2.0] {
            let mut load = NumericDecoratedLoad::new(fonts(), scale);
            for k in 1..=PRICES {
                load.frame(k);
            }
            let amounts = (LABELS / TICK_EVERY) as u64;
            let records = |load: &NumericDecoratedLoad, node: NodeId| -> Vec<KindId> {
                (load.phases().stored_segment(node))
                    .expect("a painting node")
                    .records
                    .iter()
                    .map(|(kind, _)| *kind)
                    .collect()
            };
            let [settled, owed] = load.amounts();
            let mut struck = vec![KindId::Line];
            struck.extend([KindId::Glyph; 8]);
            assert_eq!(records(&load, settled), struck, "{scale}x: a strike");
            let kinds = records(&load, owed);
            let pieces = kinds
                .iter()
                .take_while(|&&kind| kind == KindId::Line)
                .count();
            assert!(
                pieces >= 3,
                "{scale}x: cut at the comma and brackets: {kinds:?}"
            );
            assert_eq!(kinds.len(), pieces + 10, "{scale}x: {kinds:?}");
            let shapes = load.shapes();
            let stats = load.phases().paint_stats();
            for k in 1..=6 {
                let before = load.phases().visits();
                let frame = load.frame_counted(k);
                let visits = load.phases().visits().since(before);
                assert_eq!(
                    (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                    (amounts, 0, amounts),
                    "{scale}x, frame {k}: {visits:?}"
                );
                assert_eq!(frame.segments, amounts, "{scale}x, frame {k}");
                assert_eq!(frame.runs, 2 * amounts, "{scale}x, frame {k}");
                assert!(
                    frame.lines >= amounts / 2 + 3 * (amounts / 2),
                    "{scale}x, frame {k}: {frame:?}"
                );
            }
            load.frame_unseen(1);
            assert_eq!(load.shapes(), shapes, "{scale}x: drawn from the table");
            let after = load.phases().paint_stats();
            assert_eq!(
                (
                    after.pages,
                    after.chunk_moves,
                    after.over_reserve,
                    after.scratch_grows
                ),
                (
                    stats.pages,
                    stats.chunk_moves,
                    stats.over_reserve,
                    stats.scratch_grows
                ),
                "{scale}x"
            );
        }
    }

    /// A resize frame commits every label under the new width: the column
    /// and every label run Measure, the one-line labels hit, each note is
    /// shaped once at the new width, and the window's root (resized) and
    /// every label run Paint, the one-line labels at an unchanged size (the
    /// width latch). The column, resized by the jump to the widest width,
    /// declares no segment and does not paint. The note wraps at the widest
    /// width too.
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
            assert_eq!(visits.lane(PAINT), 1 + LABELS as u64, "frame {k}");
            assert_eq!(load.shapes(), (shapes + notes, 0), "frame {k}");
        }
    }

    /// A cut resize frame runs the resize's Measures and Paints, and each
    /// note, one line, is asked of the engine again at the new width (its
    /// ellipsis search inside the one request): a one-line label that fit
    /// would hit its unbounded shape and ask nothing, so each note is cut.
    /// The control: the resize's own notes wrap at the same widths.
    #[test]
    fn a_cut_resize_frame_cuts_each_note_at_the_new_width() {
        let mut load = TextLoad::resize_cut(fonts());
        let mut wraps = TextLoad::new(TextStep::Resize, fonts());
        let notes = (LABELS / NOTE_EVERY) as u64;
        for k in [1, 2, 3, 4, 1_023] {
            let (shapes, _) = load.shapes();
            let before = load.phases().visits();
            assert_eq!(
                load.frame(k),
                load.line(),
                "frame {k}: the note is one line"
            );
            assert!(
                wraps.frame(k) > wraps.line(),
                "frame {k}: the control wraps"
            );
            let visits = load.phases().visits().since(before);
            assert_eq!(visits.lane(MEASURE), 2 + LABELS as u64, "frame {k}");
            assert_eq!(visits.lane(PAINT), 1 + LABELS as u64, "frame {k}");
            assert_eq!(load.shapes(), (shapes + notes, 0), "frame {k}");
        }
    }

    /// A bold resize frame runs the resize's Measures and Paints and shapes
    /// each note once at the new width, as the resize does. The family has
    /// no bold face, so the notes draw its Regular, and each wraps to the
    /// resize's own height at every width: the same face, its glyphs keyed
    /// at the weight drawn.
    #[test]
    fn a_bold_resize_frame_shapes_each_note_in_the_regular_face() {
        let mut load = TextLoad::resize_bold(fonts());
        let mut regular = TextLoad::new(TextStep::Resize, fonts());
        let notes = (LABELS / NOTE_EVERY) as u64;
        for k in [1, 2, 3, 4, 1_023] {
            let (shapes, _) = load.shapes();
            let before = load.phases().visits();
            let note = load.frame(k);
            assert!(note > load.line(), "frame {k}: the note wraps");
            assert_eq!(note, regular.frame(k), "frame {k}: the Regular's height");
            let visits = load.phases().visits().since(before);
            assert_eq!(visits.lane(MEASURE), 2 + LABELS as u64, "frame {k}");
            assert_eq!(visits.lane(PAINT), 1 + LABELS as u64, "frame {k}");
            assert_eq!(load.shapes(), (shapes + notes, 0), "frame {k}");
        }
    }

    /// The jump row's widths: 397 device pixels a frame, modulo 1,024, so
    /// the first 1,024 frames visit every width from 800 to 1,823 once
    /// (397 is odd) and the width never moves by less than 397 pixels (or
    /// 627 the other way). The resize's own step is one pixel, as before.
    #[test]
    fn the_jump_row_visits_every_width_once_far_apart() {
        let widths: Vec<u32> = (0..1_024).map(|k| resize_width(RESIZE_JUMP, k)).collect();
        let mut sorted = widths.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (800..1_824).collect::<Vec<u32>>());
        for pair in widths.windows(2) {
            assert!(pair[0].abs_diff(pair[1]) >= 397, "{pair:?}");
        }
        assert_eq!(resize_width(RESIZE_JUMP, 1_024), widths[0], "round again");
        for k in [0, 1, 2, 1_023, 1_024, 5_000] {
            assert_eq!(resize_width(1, k), 800 + (k % 1_024) as u32, "{k}");
        }
    }

    /// A jump frame cuts every note again: each new width is a width not
    /// seen before, far from the last, so each of the ten notes is one new
    /// shape on every frame, past the timing check's measured frames (60 to
    /// 299), and the cache, which holds 10,000 shapes, evicts none. The
    /// viewport takes the jump's widths.
    #[test]
    fn a_jump_frame_cuts_each_note_every_frame() {
        let mut load = TextLoad::resize_cut_jump(fonts());
        let notes = (LABELS / NOTE_EVERY) as u64;
        for k in 1..300 {
            let (shapes, _) = load.shapes();
            assert_eq!(
                load.frame(k),
                load.line(),
                "frame {k}: the note is one line"
            );
            assert_eq!(
                load.phases().viewport().width,
                resize_width(RESIZE_JUMP, k) as f32,
                "frame {k}: the jump's width"
            );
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
    /// times as many, for its row in the A/B check notes: run in
    /// release with `--ignored --nocapture`.
    #[test]
    #[ignore = "a report: 3,000 frames of shaping"]
    fn text_resize_shapes_and_evictions_per_step() {
        let mut load = TextLoad::new(TextStep::Resize, fonts());
        for k in 0..60 {
            load.frame(k);
        }
        let (shapes, evicted) = load.shapes();
        // Each measured frame's Paints: the root and every label (the
        // column declares no segment).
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

    /// The grid grows from 5 to 9 lines and the strip from 42 to 43 quads,
    /// all after the floor's warm-up and within its 120 counted ticks.
    #[test]
    fn the_desk_grows_after_the_warm_up() {
        assert_eq!((grid_lines(0), strip_quads(0)), (5, 42));
        assert_eq!((grid_lines(39), grid_lines(40)), (5, 6));
        assert_eq!((grid_lines(111), grid_lines(112)), (8, 9));
        assert_eq!(grid_lines(10_000), 9);
        assert_eq!((strip_quads(75), strip_quads(76)), (42, 43));
        assert_eq!(strip_quads(10_000), 43);
    }

    /// A tick writes each chart's live chunk (and the grid when it grows);
    /// a pulse re-paints every chunk and writes nothing; a FULL frame
    /// writes every segment: the charts, their chunks, the grid, the strip
    /// and the crosshair.
    #[test]
    fn paint_loads_write_what_they_change() {
        let mut tick = PaintLoad::new(PaintKind::Tick);
        assert_eq!(tick.frame(0), u64::from(CHARTS) + 1);
        assert_eq!(tick.frame(38), u64::from(CHARTS) + 1, "tick 39");
        assert_eq!(
            tick.frame(39),
            u64::from(CHARTS) + 2,
            "tick 40: the grid grew"
        );
        let mut equal = PaintLoad::new(PaintKind::Equal);
        let before = equal.paint_stats();
        assert_eq!(equal.frame(0), 0);
        let after = equal.paint_stats();
        let chunks = u64::from(CHARTS * CHUNKS);
        assert_eq!(
            (after.paints - before.paints, after.equal - before.equal),
            (chunks, chunks),
            "every chunk re-painted, every one cut off"
        );
        let mut full = PaintLoad::new(PaintKind::Full);
        let segments = CHARTS * (1 + CHUNKS) + 3;
        assert_eq!(full.frame(0), u64::from(segments) + 1);
    }

    /// `core/paint_tick_full` writes every segment each frame: its FULL
    /// keeps the runs of the six live chunks the tick wrote (and of the
    /// grid when it grows), and pushes every other chunk's kept runs: what
    /// a renderer's resync of a live window does.
    #[test]
    fn a_tick_full_frame_replays_every_segment_and_keeps_the_rest() {
        let segments = u64::from(CHARTS * (1 + CHUNKS) + 3);
        let mut load = PaintLoad::new(PaintKind::TickFull);
        let before = load.paint_stats();
        assert_eq!(load.frame(0), segments + 1);
        let after = load.paint_stats();
        assert_eq!(after.fulls - before.fulls, 1);
        assert_eq!(
            after.kept_runs - before.kept_runs,
            u64::from(CHARTS),
            "the live chunks' runs kept"
        );
        assert_eq!(
            after.kept_pushes - before.kept_pushes,
            segments - u64::from(CHARTS),
            "every other run pushed as kept"
        );
    }

    /// `core/paint_first_full` and `core/paint_second_full`: each frame
    /// of a window just made writes every segment. The first keeps every
    /// run and pushes none kept; the second pushes every one kept and
    /// keeps none anew. A window's frame runs once: the next needs a new
    /// window.
    #[test]
    fn fresh_full_frames_write_every_segment() {
        let segments = u64::from(CHARTS * (1 + CHUNKS) + 3);
        let mut first = FreshPaintLoad::new(FreshKind::First);
        let mut second = FreshPaintLoad::new(FreshKind::Second);
        for _ in 0..2 {
            first.prepare();
            assert_eq!(first.frame(), segments + 1);
            let stats = first.paint_stats();
            assert_eq!(
                (stats.fulls, stats.kept_runs, stats.kept_pushes),
                (1, segments, 0)
            );
            second.prepare();
            let before = second.paint_stats();
            assert_eq!(second.frame(), segments + 1);
            let after = second.paint_stats();
            assert_eq!(
                (
                    after.fulls - before.fulls,
                    after.kept_runs - before.kept_runs,
                    after.kept_pushes - before.kept_pushes,
                ),
                (1, 0, segments)
            );
        }
    }

    /// The wake rows' counts per frame, warm: every due node's wake fires
    /// and its Paint alone runs, one store each; a scroll with nothing
    /// pending tests no view, and with all 64 pending tests each once. No
    /// row's frame writes a segment (the cutoff); a scroll's shows its
    /// row.
    #[test]
    fn paint_wake_loads_count_what_they_claim() {
        let frames = 60;
        for (kind, nodes, climbs, shown) in [
            (PaintWakeKind::Frame, 1, 0, 0),
            (PaintWakeKind::Many, WAKE_NODES as u64, 0, 0),
            (PaintWakeKind::Sparse, 1, 0, 0),
            (PaintWakeKind::Scroll, 0, 0, 1),
            (PaintWakeKind::ScrollPending, 0, WAKE_SCROLLED as u64, 1),
            (PaintWakeKind::ScrollPlain, 0, 0, 1),
        ] {
            let mut load = PaintWakeLoad::new(kind);
            load.frame(0);
            let (visits, before) = (load.visits(), load.wake_stats());
            let mut written = 0;
            for k in 1..=frames {
                written += load.frame(k);
            }
            let (visits, after) = (load.visits().since(visits), load.wake_stats());
            let stores = after.stores - before.stores;
            assert_eq!(visits.lane(PAINT), nodes * frames, "{kind:?}");
            assert_eq!(visits.lane(MEASURE) + visits.lane(PLACE), 0, "{kind:?}");
            assert_eq!(after.fired - before.fired, nodes * frames, "{kind:?}");
            assert_eq!(stores, nodes * frames, "{kind:?}: one store a Paint");
            assert_eq!(
                after.climbs - before.climbs,
                climbs * frames,
                "{kind:?}: view tests"
            );
            assert_eq!(written, shown * frames, "{kind:?}: no segment written");
        }
    }

    /// `core/paint_wake_resize_pending`'s counts per frame, warm: the
    /// label resizes (its and its box's Measure and Place run, its Paint),
    /// the 64 one-shots' Props run, no wake fires or stores, and no
    /// pending wake's view is tested again: none is under the label
    /// (F-621; the whole re-cull tested all 128 each frame).
    #[test]
    fn paint_wake_resize_pending_counts_what_it_claims() {
        let frames = 60;
        let mut load = PaintWakeLoad::new(PaintWakeKind::ResizePending);
        load.frame(0);
        let (visits, before) = (load.visits(), load.wake_stats());
        let checks = load.phases.hidden_checks();
        for k in 1..=frames {
            load.frame(k);
        }
        let (visits, after) = (load.visits().since(visits), load.wake_stats());
        assert_eq!(
            (
                visits.lane(MEASURE),
                visits.lane(PLACE),
                visits.lane(PAINT),
                visits.lane(PROPS)
            ),
            (
                2 * frames,
                2 * frames,
                frames,
                WAKE_ONESHOTS as u64 * frames
            ),
            "{visits:?}"
        );
        assert_eq!((after.fired, after.stores), (before.fired, before.stores));
        assert_eq!(after.climbs, before.climbs, "no view test");
        assert_eq!(
            after.walked, before.walked,
            "no walk: nothing listed holds a wake"
        );
        assert_eq!(load.phases.active_animations(), WAKE_ONESHOTS);
        assert_eq!(
            load.phases.hidden_checks(),
            checks,
            "no hidden check: nothing hid or showed"
        );
    }

    /// `core/paint_wake_scroll_outside`'s counts per frame, warm: the
    /// port's Props scrolls it, no wake fires or stores, and only the 64
    /// pending wakes below the port are tested again, by a walk of the
    /// port and its children; the 128 outside it are not (F-630; the
    /// whole re-cull tested all 192 each frame).
    #[test]
    fn paint_wake_scroll_outside_counts_what_it_claims() {
        let frames = 60;
        let mut load = PaintWakeLoad::new(PaintWakeKind::ScrollOutside);
        load.frame(0);
        let (visits, before) = (load.visits(), load.wake_stats());
        let mut written = 0;
        for k in 1..=frames {
            written += load.frame(k);
        }
        let (visits, after) = (load.visits().since(visits), load.wake_stats());
        assert_eq!(
            (
                visits.lane(MEASURE),
                visits.lane(PLACE),
                visits.lane(PROPS),
                visits.lane(PAINT)
            ),
            (0, 0, frames, 0),
            "{visits:?}"
        );
        assert_eq!((after.fired, after.stores), (before.fired, before.stores));
        let scrolled = WAKE_SCROLLED as u64;
        assert_eq!(after.climbs - before.climbs, scrolled * frames);
        assert_eq!(after.walked - before.walked, (scrolled + 1) * frames);
        assert_eq!(written, frames, "the scroll shows its row");
    }

    /// `core/paint_wake_move_all`'s counts per frame, warm: the shift's
    /// Place runs and moves the group, no wake fires or stores, and each
    /// of the 128 pending wakes is tested again once (the moved group
    /// holds them all: the whole re-cull, with no walk first, F-621).
    #[test]
    fn paint_wake_move_all_counts_what_it_claims() {
        let frames = 60;
        let mut load = PaintWakeLoad::new(PaintWakeKind::MoveAll);
        load.frame(0);
        let (visits, before) = (load.visits(), load.wake_stats());
        for k in 1..=frames {
            load.frame(k);
        }
        let (visits, after) = (load.visits().since(visits), load.wake_stats());
        assert_eq!(
            (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
            (0, frames, 0),
            "{visits:?}"
        );
        assert_eq!((after.fired, after.stores), (before.fired, before.stores));
        assert_eq!(after.climbs - before.climbs, WAKE_NODES as u64 * frames);
        assert_eq!(after.walked, before.walked, "no walk");
    }

    /// Warm `PaintTextLoad` frames repaint and publish the 30 cycling labels
    /// (10% of 300) with zero new shapes and zero new glyph slot assignments.
    #[test]
    fn paint_text_load_warm_frames_shape_and_assign_nothing() {
        let mut load = PaintTextLoad::new(fonts());
        for k in 1..=PRICES {
            load.frame(k);
        }
        let changed = (PAINT_TEXT_LABELS / PAINT_TEXT_CHANGE_EVERY) as u64;
        let (shapes, evicted) = load.shapes();
        let slots_before = load.slot_stats().unwrap();
        for k in 1..=6 {
            let visits_before = load.phases().visits();
            assert_eq!(load.frame(k), changed + 1, "frame {k}");
            let visits = load.phases().visits().since(visits_before);
            assert_eq!(
                (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                (changed, 0, changed),
                "frame {k}: {visits:?}"
            );
        }
        assert_eq!(load.shapes(), (shapes, evicted), "warm: zero shapes");
        assert_eq!(evicted, 0);
        let slots_after = load.slot_stats().unwrap();
        assert_eq!(
            (slots_after.assigned, slots_after.resets, slots_after.full),
            (slots_before.assigned, 0, 0),
            "warm: zero new glyph slot assignments"
        );
    }

    /// `ChainTickLoad` ticks 10% and 100% of 1,000 fixed-column numeric cells
    /// with zero shapes, zero Measure/Place runs, and zero new glyph slot
    /// assignments once digit slots are warm; sub-precision ticks backdate via
    /// `Memo<NumBuf>` and run zero Paint calls.
    #[test]
    fn chain_tick_load_shapes_nothing_and_backdates_sub_precision() {
        for (arm, expected_paints) in [
            (ChainTickArm::Pct10, (CHAIN_CELLS / 10) as u64),
            (ChainTickArm::Pct100, CHAIN_CELLS as u64),
            (ChainTickArm::SubPrecision, 0),
        ] {
            let mut load = ChainTickLoad::new(arm, fonts());
            // Warm all digit + subpixel-bin slots over a few ticks.
            for k in 0..8 {
                load.frame(k);
            }
            let (shapes_before, evicted_before) = load.shapes();
            let slots_before = load.slot_stats().unwrap();
            for k in 8..14 {
                let visits_before = load.phases().visits();
                let written = load.frame(k);
                let visits = load.phases().visits().since(visits_before);
                let expected_written = if expected_paints == 0 {
                    0
                } else {
                    expected_paints + 1
                };
                assert_eq!(written, expected_written, "{arm:?} frame {k}");
                assert_eq!(
                    (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                    (0, 0, expected_paints),
                    "{arm:?} frame {k}: {visits:?}"
                );
            }
            assert_eq!(
                load.shapes(),
                (shapes_before, evicted_before),
                "{arm:?}: zero shapes on changed values"
            );
            let slots_after = load.slot_stats().unwrap();
            assert_eq!(
                (slots_after.assigned, slots_after.resets, slots_after.full),
                (slots_before.assigned, 0, 0),
                "{arm:?}: zero new glyph slot assignments once warm"
            );
        }
    }

    /// `ChainFigureLoad` (`core/chain_tick_locale`): once warm, every one of
    /// the 1,000 money figures moves a cent each frame and is drawn again
    /// (its column is fixed, so nothing is measured or placed), each in one
    /// glyph run, with no shape and no new glyph slot.
    #[test]
    fn chain_figure_load_draws_one_run_a_figure_and_shapes_nothing() {
        let locale = Arc::new(Locale::from_raw(&fixture("en_DE").raw).0);
        let mut load = ChainFigureLoad::new(locale, fonts());
        for k in 0..8 {
            load.frame(k);
        }
        let (shapes, evicted) = load.shapes();
        let slots_before = load.slot_stats().unwrap();
        let cells = CHAIN_CELLS as u64;
        for k in 8..14 {
            let visits_before = load.phases().visits();
            let written = load.frame(k);
            let visits = load.phases().visits().since(visits_before);
            assert_eq!(written, cells + 1, "frame {k}");
            assert_eq!(load.runs(), cells, "frame {k}: one run a figure");
            assert_eq!(
                (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
                (0, 0, cells),
                "frame {k}: {visits:?}"
            );
        }
        assert_eq!(load.shapes(), (shapes, evicted), "zero shapes once warm");
        let slots_after = load.slot_stats().unwrap();
        assert_eq!(
            (slots_after.assigned, slots_after.resets, slots_after.full),
            (slots_before.assigned, 0, 0),
            "zero new glyph slot assignments once warm"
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

    /// Each frame's pointer lands on a tile, which hovers alone. The tiles
    /// draw nothing, so no frame shows, not even one that mounts a tile.
    #[test]
    fn hit_loads_hover_a_tile_each_frame() {
        for (mut load, mounts) in [
            (HitLoad::pointer_1k(), 0),
            (HitLoad::new(2_000, 1, false), 0),
            (HitLoad::new(2_000, 1, true), 1),
        ] {
            assert_eq!(load.phases.hit_indexes(), 1);
            for k in 1..=10 {
                let before = load.phases.nodes().len();
                assert_eq!(load.frame(k), 1, "frame {k}");
                assert_eq!(load.phases.nodes().len(), before + mounts);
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

    /// The focus load's click focuses the tile it lands on, and its Tab
    /// the next tile in tree order, wrapping from the last to the first.
    /// The tiles draw nothing, so no frame shows.
    #[test]
    fn the_focus_load_clicks_a_tile_then_tabs_to_the_next() {
        let mut load = FocusLoad::focus_1k();
        let root = load.phases.root();
        let tiles: Vec<_> = load.phases.nodes().children(root).unwrap().iter().collect();
        assert_eq!(tiles.len(), FocusLoad::TILES);
        // The constructor's frame 0 clicked before the first layout, on
        // nothing; frame 1's Tab starts at the first tile.
        assert_eq!(load.phases.focused(), None);
        assert_eq!(load.frame(1), 1);
        assert_eq!(load.phases.focused(), Some(tiles[0]));
        // Frame 2k clicks tile k * 7,919 mod 1,000, and frame 2k + 1's Tab
        // moves to the next one, the first after the last.
        for (k, clicked) in [(1, 919), (321, 999)] {
            assert_eq!(load.frame(2 * k), 1, "frame {}", 2 * k);
            assert_eq!(load.phases.focused(), Some(tiles[clicked]));
            assert_eq!(load.frame(2 * k + 1), 1, "frame {}", 2 * k + 1);
            let next = (clicked + 1) % FocusLoad::TILES;
            assert_eq!(load.phases.focused(), Some(tiles[next]));
        }
    }

    /// `core/focus_scopes_1k` Tabs past its toolbars into the choices, steps
    /// in them, and goes through the ordered row by its order; unmarked
    /// toolbars give the same focus.
    #[test]
    fn the_focus_scopes_load_passes_its_toolbars_and_follows_the_order() {
        let loads = [
            (FocusScopesLoad::focus_scopes_1k(), true),
            (FocusScopesLoad::unmarked(), false),
        ];
        for (mut load, marked) in loads {
            let root = load.phases.root();
            let rows: Vec<_> = load.phases.nodes().children(root).unwrap().iter().collect();
            assert_eq!(
                rows.len(),
                FocusScopesLoad::TOOLBARS + 4 + FocusScopesLoad::LABELS
            );
            let bar = load.phases.nodes().node(rows[1]).unwrap().flags();
            assert_eq!(bar.contains(NodeFlags::TAB_CONTROL), marked);
            let kids = |load: &FocusScopesLoad, at: usize| -> Vec<NodeId> {
                load.phases
                    .nodes()
                    .children(rows[at])
                    .unwrap()
                    .iter()
                    .collect()
            };
            let choices = kids(&load, FocusScopesLoad::TOOLBARS + 1);
            let ordered = kids(
                &load,
                FocusScopesLoad::TOOLBARS + 2 + FocusScopesLoad::LABELS,
            );
            for (k, at) in [(0, 0), (1, 1), (2, 7), (3, 7), (4, 1), (5, 1), (6, 7)] {
                load.frame(k);
                let want = if k % 4 < 2 { choices[at] } else { ordered[at] };
                assert_eq!(load.phases.focused(), Some(want), "frame {k}");
            }
        }
    }

    /// `core/focus_tabs_1k` Tabs forward and backward across hidden pages,
    /// and hides the focused page while showing the next page each cycle,
    /// exercising both `tab_walk` (Tab's second scan, past hidden nodes) and
    /// `check_hidden` (F-626).
    #[test]
    fn the_focus_tabs_load_tabs_across_hidden_pages_and_hides_and_shows() {
        let mut load = FocusTabsLoad::focus_tabs_1k();
        let root = load.phases.root();
        let children: Vec<_> = load.phases.nodes().children(root).unwrap().iter().collect();
        assert_eq!(children.len(), FocusTabsLoad::PAGES + 2);
        let footer = children[FocusTabsLoad::PAGES + 1];
        let page_fields: Vec<Vec<NodeId>> = (0..FocusTabsLoad::PAGES)
            .map(|p| {
                load.phases
                    .nodes()
                    .children(children[p + 1])
                    .unwrap()
                    .iter()
                    .collect()
            })
            .collect();
        assert_eq!(page_fields[1].len(), FocusTabsLoad::PER_PAGE);
        assert_eq!(page_fields[2].len(), FocusTabsLoad::PER_PAGE);

        // Two full 4-frame cycles: active = 1, then active = 2, then back to 1.
        for (cycle, active) in [(0u64, 1usize), (1u64, 2usize)] {
            let base = cycle * 4;
            // Frame 0: click header + Tab across leading hidden page(s) -> active[0].
            assert_eq!(load.frame(base), 1);
            assert_eq!(load.phases.focused(), Some(page_fields[active][0]));
            // Frame 1: click footer + Shift-Tab across trailing hidden page(s) -> active[249].
            assert_eq!(load.frame(base + 1), 1);
            assert_eq!(
                load.phases.focused(),
                Some(page_fields[active][FocusTabsLoad::PER_PAGE - 1])
            );
            // Frame 2: Tab from active[249] across trailing hidden page(s) -> footer.
            assert_eq!(load.frame(base + 2), 1);
            assert_eq!(load.phases.focused(), Some(footer));
            // Frame 3: click active[0], switch tab -> hidden focus falls back via check_hidden.
            assert_eq!(load.frame(base + 3), 0);
            assert_eq!(load.phases.focused(), None);
        }
        assert_eq!(load.active, 1);
    }

    /// `core/key_route` keeps focus on its depth-8 leaf and dispatches
    /// unhandled key events all the way up its `KEYS` ancestors (MT-24a).
    #[test]
    fn the_key_route_load_dispatches_unhandled_keys_along_the_focus_path() {
        let mut load = KeyRouteLoad::new();
        assert!(load.phases.focused().is_some());
        let first = load.frame(0);
        assert_eq!(
            first, 1,
            "unhandled press reaches root; its unrecorded release goes to no node"
        );
        assert_eq!(load.frame(1), 2);
    }

    /// `core/key_route_unfocused*` (F-932): with nothing focused, a press
    /// goes to the root alone with no key home named or with four stale
    /// ones, through the one home named first, and through the oldest of
    /// four when the three newest sleep; each frame's own debug check holds
    /// the route, and the homes' and root's counts say the same here. What
    /// each row passes over is pinned too: the homes on the three hidden
    /// pages sleep (not only hidden by the layout), and the four stale
    /// homes stay named through every frame (no naming freed their places).
    /// Not pinned: that the sleeping homes keep `KEYS` (no test reads a
    /// node's flags here); the load mounts all four with it.
    #[test]
    fn the_unfocused_key_route_loads_take_their_routes() {
        for which in [
            UnfocusedHomes::None,
            UnfocusedHomes::One,
            UnfocusedHomes::FourOldestHears,
            UnfocusedHomes::FourStale,
        ] {
            let mut load = KeyRouteUnfocusedLoad::new(which);
            assert_eq!(load.phases.focused(), None, "{which:?}");
            let hears = match which {
                UnfocusedHomes::One | UnfocusedHomes::FourOldestHears => Some(load.homes[0]),
                UnfocusedHomes::None | UnfocusedHomes::FourStale => None,
            };
            assert_eq!(load.key_home(), hears, "{which:?}");
            let named: Vec<NodeId> = match which {
                UnfocusedHomes::None => Vec::new(),
                UnfocusedHomes::One => vec![load.homes[0]],
                UnfocusedHomes::FourOldestHears | UnfocusedHomes::FourStale => {
                    load.homes.iter().rev().copied().collect()
                }
            };
            assert_eq!(
                load.phases.key_homes_named(),
                named,
                "{which:?}: the homes named, the newest first"
            );
            let sleeps = |load: &KeyRouteUnfocusedLoad, when: &str| {
                if which != UnfocusedHomes::FourStale {
                    for (i, &home) in load.homes.iter().enumerate() {
                        assert_eq!(
                            load.phases.asleep(home),
                            i != 0,
                            "{which:?} {when}: home {i} sleeps on a hidden page, the first page's does not"
                        );
                    }
                }
            };
            sleeps(&load, "before the frames");
            for k in 0..64 {
                assert_eq!(
                    load.frame(k),
                    k + 1,
                    "{which:?}: the press reaches the root"
                );
            }
            assert_eq!(
                load.phases.key_homes_named(),
                named,
                "{which:?}: the frames name and free no home"
            );
            sleeps(&load, "after the frames");
            for (i, &home) in load.homes.iter().enumerate() {
                let want = match which {
                    UnfocusedHomes::FourStale => None,
                    _ if Some(home) == hears => Some(64),
                    _ => Some(0),
                };
                assert_eq!(load.keys(home), want, "{which:?}: home {i}");
            }
        }
    }

    /// `core/key_route_deadline` (1.3 P0) moves the pointer over its leaf
    /// and sends the key route's press and release, while the leaf's
    /// deadline an hour away stays held through every dispatch and never
    /// fires.
    #[test]
    fn the_key_route_deadline_load_holds_its_deadline_through_moves_and_keys() {
        let mut load = KeyRouteDeadlineLoad::new();
        let held = load.route.now + KeyRouteDeadlineLoad::AHEAD;
        assert_eq!(load.held(), Some(held), "the leaf holds its deadline");
        let leaf = load.route.phases.focused().expect("the leaf is focused");
        for k in 0..64 {
            assert_eq!(load.frame(k), k + 1, "the press reaches the root");
            assert_eq!(
                load.route.phases.pointer(),
                Some(Point::new(2.0 + (k % 2) as f32 * 4.0, 5.0)),
                "the pointer moves every frame"
            );
            assert_eq!(load.route.phases.hovered().last(), Some(leaf));
        }
        assert_eq!(
            load.held(),
            Some(held),
            "the deadline stays held: none fired"
        );
    }

    /// MT-24's key-route arms (`MT-D2 §6.1`):
    /// - `typing`: `Preempt` binary-search miss + focused `TEXT_ENTRY` field handles press + `Direct` release (`0` `LastStop`).
    /// - `both`: `Preempt` miss + full focus path (`root` reached) + `LastStop` delivery.
    /// - `planted_linear_scan`: scans all 4,096 rows per press vs ≤ 6 binary-search probes.
    #[test]
    fn the_key_route_hotkeys_loads_deliver_preempt_typing_both_and_planted_scan() {
        use super::{KeyRouteHotkeysLoad, KeyRouteHotkeysNode, KeyRouteNode};
        let mut typing = KeyRouteHotkeysLoad::typing();
        assert_eq!(
            typing.frame(0),
            3,
            "1 Preempt + field press + field release"
        );
        let h_typing = typing
            .phases
            .body::<KeyRouteHotkeysNode>(typing.hotkeys)
            .unwrap();
        assert_eq!((h_typing.preempts, h_typing.last_stops), (1, 0));
        assert!(
            h_typing.probes <= 6,
            "32-row binary search takes <= 6 probes: {}",
            h_typing.probes
        );
        assert_eq!(
            typing
                .phases
                .body::<KeyRouteNode>(typing.phases.root())
                .unwrap()
                .keys,
            0,
            "focused field handled press so root saw nothing"
        );

        let mut both = KeyRouteHotkeysLoad::both();
        assert_eq!(both.frame(0), 3, "1 Preempt + 1 LastStop + leaf route");
        let h_both = both
            .phases
            .body::<KeyRouteHotkeysNode>(both.hotkeys)
            .unwrap();
        assert_eq!((h_both.preempts, h_both.last_stops), (1, 1));
        assert_eq!(
            both.phases
                .body::<KeyRouteNode>(both.phases.root())
                .unwrap()
                .keys,
            1,
            "unhandled press traversed the full route to root before LastStop"
        );

        let mut planted = KeyRouteHotkeysLoad::planted_linear_scan();
        assert_eq!(planted.frame(0), 3);
        let h_planted = planted
            .phases
            .body::<KeyRouteHotkeysNode>(planted.hotkeys)
            .unwrap();
        assert_eq!(
            h_planted.probes, 4_096,
            "planted 4,096-row linear scan probes every row on Preempt miss"
        );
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

    /// `core/oneshot_hidden_64` keeps 64 live hidden one-shots while a visible
    /// sibling pacer drives frames: warm, only the 1 visible pacer runs
    /// `Props` and writes 1 prop row per frame (0 hidden `Props` runs, F-627).
    #[test]
    fn hidden_oneshot_load_keeps_64_hidden_shots_and_drives_pacer() {
        let frames = 60;
        let mut load = HiddenOneshotLoad::new();
        assert_eq!(load.phases().active_animations(), HIDDEN_ONESHOTS);
        let next = load.start + std::time::Duration::from_millis(16);
        assert!(
            !load.phases().wants_frame_at(next),
            "hidden one-shots ask for no frame"
        );
        load.frame(0);
        let before = load.visits();
        let mut written = 0;
        for k in 1..=frames {
            written += load.frame(k);
        }
        let visits = load.visits().since(before);
        assert_eq!(
            visits.lane(PROPS),
            frames,
            "only the visible pacer runs Props; 64 hidden one-shots do 0 Props work: {visits:?}"
        );
        assert_eq!(
            visits.lane(MEASURE) + visits.lane(PLACE) + visits.lane(PAINT),
            0,
            "{visits:?}"
        );
        assert_eq!(
            written,
            2 * frames,
            "1 pacer prop row written + 1 frame shown per frame (0 hidden row writes)"
        );
        assert_eq!(load.phases().active_animations(), HIDDEN_ONESHOTS);
    }

    /// `core/loop_scroll_outside`'s and `core/loop_move_outside`'s counts
    /// per frame, warm: the port's Props scrolls it, or the shift's Place
    /// moves the group, and no loop's Props runs (each waits for its next
    /// step, an hour's eighth out); the 128 loops stay registered (F-631).
    #[test]
    fn loop_outside_loads_change_what_they_claim_and_run_no_loop() {
        let frames = 60;
        for (kind, lanes) in [
            (LoopOutsideKind::Scroll, (0, 0, frames, 0)),
            (LoopOutsideKind::Move, (0, frames, 0, 0)),
        ] {
            let mut load = LoopOutsideLoad::new(kind);
            assert_eq!(load.phases().active_animations(), LOOP_NODES, "{kind:?}");
            load.frame(0);
            let before = load.visits();
            let stats_before = load.phases().loop_vis_stats();
            let mut written = 0;
            for k in 1..=frames {
                written += load.frame(k);
            }
            let visits = load.visits().since(before);
            let stats_after = load.phases().loop_vis_stats();
            assert_eq!(
                stats_after, stats_before,
                "{kind:?}: warm frames outside loops must do 0 climbs/walks/whole syncs"
            );
            assert_eq!(
                (
                    visits.lane(MEASURE),
                    visits.lane(PLACE),
                    visits.lane(PROPS),
                    visits.lane(PAINT)
                ),
                lanes,
                "{kind:?}: {visits:?}"
            );
            if kind == LoopOutsideKind::Scroll {
                assert_eq!(written, 2 * frames, "the scroll shows its row");
            }
            assert_eq!(load.phases().active_animations(), LOOP_NODES, "{kind:?}");
        }
    }

    /// `core/loop_move_all`'s counts, warm: each frame the shift's Place
    /// runs and moves all [`LOOP_NODES`] loops, and no loop's Props runs.
    #[test]
    fn loop_move_all_load_moves_every_loop_and_runs_no_loop() {
        let frames = 60;
        let mut load = LoopOutsideLoad::new(LoopOutsideKind::MoveAll);
        assert_eq!(load.phases().active_animations(), LOOP_NODES);
        load.frame(0);
        let before = load.visits();
        let stats_before = load.phases().loop_vis_stats();
        for k in 1..=frames {
            load.frame(k);
        }
        let visits = load.visits().since(before);
        // Every move reaches every loop, so each frame falls back to the
        // whole sync (F-631): the case the scoping cannot shorten.
        let stats_after = load.phases().loop_vis_stats();
        assert_eq!(stats_after.2 - stats_before.2, frames, "whole syncs");
        assert_eq!(
            (
                visits.lane(MEASURE),
                visits.lane(PLACE),
                visits.lane(PROPS),
                visits.lane(PAINT)
            ),
            (0, frames, 0, 0),
            "{visits:?}"
        );
        assert_eq!(load.phases().active_animations(), LOOP_NODES);
    }

    /// `core/loop_toggle`'s counts, warm: an even frame cancels the last
    /// loop and runs nothing; an odd one registers it again, climbs only
    /// that 1 node (0 walks, 0 whole syncs), and its Props runs once (F-631).
    #[test]
    fn loop_toggle_load_cancels_and_registers_by_turns() {
        let mut load = LoopOutsideLoad::new(LoopOutsideKind::Toggle);
        assert_eq!(load.phases().active_animations(), LOOP_NODES);
        load.frame(0);
        load.frame(1);
        for k in 2..=61 {
            let before = load.visits();
            let stats_before = load.phases().loop_vis_stats();
            load.frame(k);
            let visits = load.visits().since(before);
            let stats_after = load.phases().loop_vis_stats();
            let odd = u64::from(!k.is_multiple_of(2));
            assert_eq!(
                (
                    stats_after.0 - stats_before.0,
                    stats_after.1 - stats_before.1,
                    stats_after.2 - stats_before.2,
                ),
                (odd, 0, 0),
                "frame {k}: toggle must climb only the 1 re-registered loop"
            );
            assert_eq!(
                (
                    visits.lane(MEASURE),
                    visits.lane(PLACE),
                    visits.lane(PROPS),
                    visits.lane(PAINT)
                ),
                (0, 0, odd, 0),
                "frame {k}: {visits:?}"
            );
            let live = LOOP_NODES - usize::from(k.is_multiple_of(2));
            assert_eq!(load.phases().active_animations(), live, "frame {k}");
        }
    }

    /// `core/layout_resize_100k`: 100,002 nodes (3,125 rows of 31 children,
    /// plus root and column) resize with every row and flex leaf measuring
    /// while all fixed bars hit their committed entries.
    #[test]
    fn a_layout_resize_100k_frame_runs_every_row_and_flex_leaf() {
        let mut load = LayoutLoad::new(LayoutStep::Resize100k);
        assert_eq!(
            load.phases().nodes().len(),
            1 + 1 + super::ROWS_100K * (1 + super::BARS)
        );
        let before = load.phases().visits();
        let width = load.frame(1);
        let visits = load.phases().visits().since(before);
        // Viewport 801 - 30 * 20 = 201 for the flex leaf.
        assert_eq!(width, 201);
        let rows = super::ROWS_100K as u64;
        assert_eq!(visits.lane(MEASURE), 2 + 2 * rows, "{visits:?}");
        assert_eq!(
            visits.layout_hits(),
            rows * (super::BARS as u64 - 1),
            "{visits:?}"
        );
    }

    /// `core/layout_boxed_1k`: 1,000 leaves with node-level `BoxProps::width(120)`
    /// produce identical leaf rects to 1,000 `SizedBox::width(120)` + leaf pairs
    /// while holding half the nodes (1,002 vs 2,002), half the Measure visits
    /// (1,001 vs 2,001), and 1 vs 1,001 Place visits per frame.
    #[test]
    fn boxed_load_matches_sized_box_and_halves_measure_visits() {
        let mut boxed = super::BoxedLoad::new();
        let mut wrapped = super::BoxedLoad::wrapped();
        let n = super::BOXED_LEAVES as u64;
        assert_eq!(boxed.phases().nodes().len(), 2 + super::BOXED_LEAVES);
        assert_eq!(wrapped.phases().nodes().len(), 2 + 2 * super::BOXED_LEAVES);

        for k in 1..=6 {
            let b_before = boxed.phases().visits();
            let w_before = wrapped.phases().visits();
            let b_out = boxed.frame(k);
            let w_out = wrapped.frame(k);
            let b_v = boxed.phases().visits().since(b_before);
            let w_v = wrapped.phases().visits().since(w_before);

            assert_eq!(b_out, w_out, "frame {k}: identical total height");
            assert_eq!(
                boxed.phases().abs_rect(boxed.first()),
                wrapped.phases().abs_rect(wrapped.first()),
                "frame {k}: first leaf abs_rect"
            );
            assert_eq!(
                boxed.phases().abs_rect(boxed.last()),
                wrapped.phases().abs_rect(wrapped.last()),
                "frame {k}: last leaf abs_rect"
            );
            assert_eq!(
                boxed.phases().rect(boxed.first()).unwrap()[2],
                120.0,
                "frame {k}: fixed width 120"
            );
            assert_eq!(
                (b_v.lane(MEASURE), b_v.lane(PLACE), b_v.placements()),
                (n + 1, n + 1, n),
                "frame {k} boxed: {b_v:?}"
            );
            assert_eq!(
                (w_v.lane(MEASURE), w_v.lane(PLACE), w_v.placements()),
                (2 * n + 1, 2 * n + 1, 2 * n),
                "frame {k} wrapped: {w_v:?}"
            );
        }
    }
}
