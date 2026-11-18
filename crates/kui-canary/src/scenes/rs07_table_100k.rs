//! RS-07 `canary_table_100k`: a 100k-row kui-table under wheel flings, a
//! thumb drag and 20 upserts/s (frame budget §5.3; AT-04 to AT-06).
//!
//! Forward-looking: client-app has no live 100k-row table, so this scene is a
//! superset of its workload. T1 runs the three workloads in one 60 Hz run:
//! the thumb drag first, while the table shows row 0 and the thumb sits at
//! the top of its track; then five flings toward row 0; then two more under
//! the upsert feed. T2 scrolls one row per frame, so every frame repaints
//! the table. T3 replays the drag and the flings at 120 Hz (`t3::runner`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui::component::{AnyElement, AnyView, EventTimestamp};
use kui::composites::{ScrollbarVisibility, VirtualGridElement};
use kui::event::WheelSequenceId;
use kui::interaction::ElementId;
use kui::layout::Rect;
use kui::lifecycle::RuntimeContext;
use kui::{HStack, LayoutModifiers, TextView, VStack};
use kui_perf_harness::Scene;
use kui_perf_schema::Metric;
use kui_table::{
    ColumnCapabilities, ColumnWidth, InMemoryTableColumnSource, InMemoryTableDataSource,
    IntentCompletion, IntentReceipt, IntentState, IntentToken, RowHeight, SortDescriptor,
    SortDirection, SortRequest, Table, TableColumnDescriptor, TableColumnSource, TableDataError,
    TableDataSource,
};
use kui_test::Harness;
use parking_lot::Mutex;

use crate::census::{bounds_of_first, find_first};
use crate::chrome::{self, ChromeHandles};
use crate::fling::{FlingDirection, FlingScript};
use crate::probe::{
    HarnessProbe, ReplicaReadings, TableReadings, move_pointer, press_at, scroll_at, wheel_sequence,
};
use crate::scene::{
    CanaryScene, FRAME_DT, FramePopulation, LiveStimulus, SceneConfig, SceneId, T3Script, Tier,
    frame_elapsed,
};
use crate::t1::distribution;

/// The offscreen tiers' frame rate.
pub const T1_HZ: u64 = 60;
/// The thumb drag's pointer rate (I-34: a driver constant, not a script field).
pub const THUMB_DRAG_HZ: u64 = 120;
/// One drag across the whole range.
pub const THUMB_DRAG_SECONDS: u64 = 5;
/// Pointer moves in one drag.
pub const DRAG_STEPS: u64 = THUMB_DRAG_HZ * THUMB_DRAG_SECONDS;
/// 120 Hz pointer moves per 60 Hz T1 frame.
pub const DRAG_MOVES_PER_FRAME: u64 = THUMB_DRAG_HZ / T1_HZ;
/// T1 drag frames.
pub const DRAG_FRAMES: u64 = DRAG_STEPS / DRAG_MOVES_PER_FRAME;
/// One 2 s fling at 60 Hz.
pub const FLING_FRAMES: u64 = 120;
/// Flings in the wheel phase (frame budget §5.3: "5 × 2 s").
pub const WHEEL_FLINGS: u64 = 5;
/// Flings under the upsert feed.
pub const UPSERT_FLINGS: u64 = 2;
/// The first wheel frame.
pub const WHEEL_START: u64 = DRAG_FRAMES;
/// The first frame under upserts.
pub const UPSERT_START: u64 = WHEEL_START + WHEEL_FLINGS * FLING_FRAMES;
/// T1 frames.
pub const T1_FRAMES: u64 = UPSERT_START + UPSERT_FLINGS * FLING_FRAMES;
/// T2 frames: the first frame and 120 one-row scrolls.
pub const T2_FRAMES: u64 = 121;
/// Upserts per second.
pub const UPSERT_HZ: u64 = 20;
/// A sort intent every this many upserts.
pub const SORT_EVERY_UPSERTS: u64 = 40;
/// An upsert touches every this-many-th row.
pub const UPSERT_STRIDE: usize = 20;
/// Row height, logical px.
pub const ROW_HEIGHT: f64 = 24.0;
/// The thumb is grabbed this far inside the track's end.
pub const THUMB_GRAB: f32 = 8.0;
/// The column sort intents name.
pub const SORT_COLUMN: TableColumn = TableColumn::Size;

const _: () = assert!(
    THUMB_DRAG_HZ.is_multiple_of(T1_HZ),
    "whole pointer moves per T1 frame"
);

const RS07_SCRIPTS: [T3Script; 3] = [
    T3Script::TableWheel,
    T3Script::TableThumbDrag,
    T3Script::TableUpserts,
];
const VENUES: [&str; 6] = ["XNAS", "XNYS", "ARCX", "BATS", "IEXG", "EDGX"];

/// What a T1 frame drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum T1Phase {
    /// Drag frame `n`: `DRAG_MOVES_PER_FRAME` pointer moves.
    Drag(u64),
    /// Wheel frame `n`.
    Wheel(u64),
    /// Frame `n` under the upsert feed.
    Upsert(u64),
}

/// The phase of T1 `frame`.
pub const fn t1_phase(frame: u64) -> T1Phase {
    if frame < WHEEL_START {
        T1Phase::Drag(frame)
    } else if frame < UPSERT_START {
        T1Phase::Wheel(frame - WHEEL_START)
    } else {
        T1Phase::Upsert(frame - UPSERT_START)
    }
}

/// RS-07's columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableColumn {
    /// Synthetic symbol.
    Symbol,
    /// Last price.
    Last,
    /// Size (sortable).
    Size,
    /// Change, in percent.
    Change,
    /// Venue code.
    Venue,
    /// Row key.
    Id,
}

impl TableColumn {
    /// Every column with its fixed width.
    pub const ALL: [(Self, f64); 6] = [
        (Self::Symbol, 110.0),
        (Self::Last, 90.0),
        (Self::Size, 80.0),
        (Self::Change, 80.0),
        (Self::Venue, 70.0),
        (Self::Id, 90.0),
    ];

    /// The header label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Symbol => "Symbol",
            Self::Last => "Last",
            Self::Size => "Size",
            Self::Change => "Change",
            Self::Venue => "Venue",
            Self::Id => "Id",
        }
    }
}

/// One synthetic row (no real instruments).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRow {
    /// The stable row key.
    pub id: u64,
    /// `S` and six digits.
    pub symbol: Arc<str>,
    /// Last price in cents.
    pub last_cents: i64,
    /// Size.
    pub size: u64,
    /// Change in basis points.
    pub change_bp: i32,
    /// Venue code.
    pub venue: Arc<str>,
}

const fn mix(a: u64, b: u64) -> u64 {
    let mut z = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_add(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// `count` deterministic rows, keyed 0..count.
pub fn synthetic_rows(count: u64) -> Vec<TableRow> {
    let venues: Vec<Arc<str>> = VENUES.iter().map(|venue| Arc::from(*venue)).collect();
    (0..count)
        .map(|id| TableRow {
            id,
            symbol: Arc::from(format!("S{id:06}")),
            last_cents: 1_000 + (mix(id, 1) % 500_000) as i64,
            size: 100 + mix(id, 2) % 10_000,
            change_bp: (mix(id, 3) % 2_001) as i32 - 1_000,
            venue: Arc::clone(&venues[(mix(id, 4) % VENUES.len() as u64) as usize]),
        })
        .collect()
}

/// Upsert `revision`: new prices, sizes and changes on every
/// `UPSERT_STRIDE`-th row from `revision % UPSERT_STRIDE`; returns their indices.
pub fn touch(rows: &mut [TableRow], revision: u64) -> Vec<usize> {
    let start = (revision % UPSERT_STRIDE as u64) as usize;
    let changed: Vec<usize> = (start..rows.len()).step_by(UPSERT_STRIDE).collect();
    for &index in &changed {
        let row = &mut rows[index];
        let noise = mix(row.id, revision);
        row.last_cents = (row.last_cents + (noise % 101) as i64 - 50).max(1);
        row.size = 100 + (noise >> 8) % 10_000;
        row.change_bp = ((noise >> 24) % 2_001) as i32 - 1_000;
    }
    changed
}

/// The text of `row`'s `column` cell.
pub fn cell_text(row: &TableRow, column: TableColumn) -> String {
    match column {
        TableColumn::Symbol => row.symbol.to_string(),
        TableColumn::Last => format!("{}.{:02}", row.last_cents / 100, row.last_cents % 100),
        TableColumn::Size => row.size.to_string(),
        TableColumn::Change => {
            let sign = if row.change_bp < 0 { '-' } else { '+' };
            let magnitude = row.change_bp.unsigned_abs();
            format!("{sign}{}.{:02}%", magnitude / 100, magnitude % 100)
        }
        TableColumn::Venue => row.venue.to_string(),
        TableColumn::Id => row.id.to_string(),
    }
}

fn descriptor(
    column: TableColumn,
    width: f64,
) -> Result<TableColumnDescriptor<TableRow, TableColumn>, TableDataError> {
    Ok(TableColumnDescriptor::<TableRow, TableColumn>::custom(
        column,
        column.label(),
        ColumnWidth::fixed(width)?,
        ColumnCapabilities {
            sortable: column == SORT_COLUMN,
            ..ColumnCapabilities::default()
        },
        Arc::new(move |_| Box::new(TextView::new(column.label())) as Box<dyn AnyView>),
        Arc::new(|context| {
            Box::new(TextView::new(cell_text(context.input, *context.column_key)))
                as Box<dyn AnyView>
        }),
        Arc::new(move |row: &TableRow| -> Arc<str> { Arc::from(cell_text(row, column)) }),
    ))
}

/// Which counter an intent that does not commit moves.
#[derive(Clone, Copy, Debug)]
enum Issued {
    Upsert,
    Sort,
}

/// RS-07's upserts (20/s) and sort intents (every 40th upsert).
pub struct UpsertFeed {
    data: Arc<InMemoryTableDataSource<TableRow, u64, TableColumn>>,
    rows: Mutex<Vec<TableRow>>,
    issued: AtomicU64,
    failed: AtomicU64,
    sorts: AtomicU64,
    sorts_rejected: AtomicU64,
    caller_ns: Mutex<Vec<u64>>,
    /// Accepted intents not yet settled. The feed reads them with `state()`
    /// on later ticks and never awaits on its own thread.
    unsettled: Mutex<Vec<(Issued, IntentCompletion)>>,
}

impl UpsertFeed {
    fn new(
        data: Arc<InMemoryTableDataSource<TableRow, u64, TableColumn>>,
        rows: Vec<TableRow>,
    ) -> Self {
        Self {
            data,
            rows: Mutex::new(rows),
            issued: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            sorts: AtomicU64::new(0),
            sorts_rejected: AtomicU64::new(0),
            caller_ns: Mutex::new(Vec::new()),
            unsettled: Mutex::new(Vec::new()),
        }
    }

    /// Issue every upsert due `elapsed` after the feed started.
    pub fn catch_up(&self, elapsed: Duration) {
        let due = u64::try_from(elapsed.as_micros())
            .unwrap_or(u64::MAX)
            .saturating_mul(UPSERT_HZ)
            / 1_000_000;
        while self.issued.load(Ordering::Acquire) < due {
            self.upsert_once();
        }
    }

    fn upsert_once(&self) {
        self.read_settled();
        let mut rows = self.rows.lock();
        let revision = self.issued.fetch_add(1, Ordering::AcqRel) + 1;
        let changed = touch(&mut rows, revision);
        let started = Instant::now();
        let result = self.apply(&rows, &changed);
        let caller = started.elapsed();
        drop(rows);
        self.caller_ns
            .lock()
            .push(u64::try_from(caller.as_nanos()).unwrap_or(u64::MAX));
        if let Err(error) = result {
            self.failed.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(revision, ?error, "RS-07 upsert refused");
        }
        if revision.is_multiple_of(SORT_EVERY_UPSERTS) {
            self.sort(revision / SORT_EVERY_UPSERTS);
        }
    }

    /// The one upsert call site: a keyed upsert of the `changed` rows.
    ///
    /// The caller's time covers cloning the changed rows into the batch,
    /// O(changed); the source applies the batch on its worker and publishes
    /// only the display rows it changed.
    fn apply(&self, rows: &[TableRow], changed: &[usize]) -> Result<(), TableDataError> {
        let token = IntentToken::fresh()?;
        let receipt = self.data.upsert(
            token,
            changed
                .iter()
                .map(|&index| (rows[index].id, rows[index].clone())),
        );
        self.track(Issued::Upsert, receipt)
    }

    /// Keep an accepted intent's completion for [`Self::read_settled`];
    /// a rejection at admission is the caller's error.
    fn track(&self, issued: Issued, receipt: IntentReceipt) -> Result<(), TableDataError> {
        match receipt {
            IntentReceipt::Accepted { completion, .. } => {
                self.unsettled.lock().push((issued, completion));
                Ok(())
            }
            IntentReceipt::Rejected { error, .. } => Err(error),
        }
    }

    /// Drop every completion that has settled. One that settled
    /// `Superseded` or `Rejected` is a dropped intent: it counts in
    /// `failed` (upserts) or `sorts_rejected` (sorts).
    fn read_settled(&self) {
        self.unsettled
            .lock()
            .retain(|(issued, completion)| match completion.state() {
                IntentState::Pending => true,
                IntentState::Committed => false,
                IntentState::Superseded { .. } | IntentState::Rejected { .. } => {
                    let dropped = match issued {
                        Issued::Upsert => &self.failed,
                        Issued::Sort => &self.sorts_rejected,
                    };
                    dropped.fetch_add(1, Ordering::Relaxed);
                    false
                }
            });
    }

    fn sort(&self, round: u64) {
        self.sorts.fetch_add(1, Ordering::Relaxed);
        let direction = if round % 2 == 1 {
            SortDirection::Descending
        } else {
            SortDirection::Ascending
        };
        let receipt = IntentToken::fresh().map(|token| {
            self.data.request_sort(SortRequest {
                token,
                descriptors: Arc::from([SortDescriptor {
                    column: SORT_COLUMN,
                    direction,
                }]),
            })
        });
        if receipt
            .and_then(|receipt| self.track(Issued::Sort, receipt))
            .is_err()
        {
            self.sorts_rejected.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl LiveStimulus for UpsertFeed {
    fn period(&self) -> Duration {
        Duration::from_millis(5)
    }

    fn step(&self, elapsed: Duration) {
        self.catch_up(elapsed);
    }
}

#[derive(Clone, Copy, Debug)]
struct GridReading {
    built: u64,
    realized: u64,
}

#[derive(Default)]
struct Drive {
    grid: Option<Rect>,
    track: Option<Rect>,
    epoch: Option<Instant>,
    last_grid: Option<GridReading>,
    cells_built: Vec<u64>,
    realized: Vec<u64>,
}

/// The pointer at drag step `step` of `DRAG_STEPS`: from the grab point at
/// the top of `track` to the same point at its bottom.
pub fn thumb_drag_point(track: Rect, step: u64) -> (f32, f32) {
    let travel = (track.height() - 2.0 * THUMB_GRAB).max(0.0);
    let fraction = step.min(DRAG_STEPS) as f32 / DRAG_STEPS as f32;
    (
        track.right() - 2.0,
        track.top() + THUMB_GRAB + travel * fraction,
    )
}

/// The vertical scrollbar track: the grid's tall auxiliary child after its
/// realized cells (kui-table's interaction tests find it the same way).
pub fn scrollbar_track(harness: &mut Harness) -> Option<Rect> {
    let ids: Vec<ElementId> = {
        let root = harness.container_mut().reconciler().root()?;
        let element: &dyn AnyElement = find_first::<VirtualGridElement>(root)?;
        let grid = element.as_any().downcast_ref::<VirtualGridElement>()?;
        element
            .children()
            .get(grid.realized_count()..)?
            .iter()
            .map(|child| child.as_element().element_id())
            .collect()
    };
    ids.into_iter()
        .filter_map(|id| harness.bounds_of(id))
        .find(|bounds| bounds.height() > bounds.width() * 2.0)
}

fn grid_reading(harness: &mut Harness) -> Option<GridReading> {
    let root = harness.container_mut().reconciler().root()?;
    let element: &dyn AnyElement = find_first::<VirtualGridElement>(root)?;
    let diagnostics = element
        .as_any()
        .downcast_ref::<VirtualGridElement>()?
        .diagnostics_snapshot();
    Some(GridReading {
        built: (diagnostics.mounts + diagnostics.reconciled_cells) as u64,
        realized: diagnostics.realized_cells as u64,
    })
}

/// RS-07.
pub struct Table100kScene {
    config: SceneConfig,
    chrome: ChromeHandles,
    probe: HarnessProbe,
    feed: Arc<UpsertFeed>,
    data: Arc<InMemoryTableDataSource<TableRow, u64, TableColumn>>,
    columns: Arc<InMemoryTableColumnSource<TableRow, TableColumn>>,
    drive: Mutex<Drive>,
    /// The data source's worker is paused and its jobs run on the frame
    /// thread, in `tick` (`with_inline_upserts`).
    inline_upserts: bool,
    // Declared last, so it drops after the sources whose workers run on it.
    #[expect(dead_code, reason = "held so the sources' workers keep running")]
    runtime: tokio::runtime::Runtime,
}

impl Table100kScene {
    /// RS-07 for `config`, with `config.weights.table_rows` rows.
    pub fn new(config: SceneConfig) -> Self {
        Self::build(config, false)
    }

    /// RS-07 with the data source's worker paused: each frame's upsert and
    /// sort jobs run on the calling thread at the end of `tick`
    /// (`drain_worker_inline`), as the table benchmark rows do, so their
    /// work and allocations are the frame thread's and repeat from run to
    /// run. The threaded scene is what production's scheduling does.
    pub fn with_inline_upserts(config: SceneConfig) -> Self {
        Self::build(config, true)
    }

    fn build(config: SceneConfig, inline_upserts: bool) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("canary-rs07")
            .enable_all()
            .build()
            .expect("RS-07's table runtime builds");
        let context = RuntimeContext::new(runtime.handle().clone());
        let rows = synthetic_rows(config.weights.table_rows);
        let keyed = rows.iter().map(|row| (row.id, row.clone())).collect();
        let data = Arc::new(
            if inline_upserts {
                InMemoryTableDataSource::new_with_paused_worker(context.clone(), keyed)
            } else {
                InMemoryTableDataSource::new(context.clone(), keyed)
            }
            .expect("RS-07's rows have unique keys"),
        );
        data.register_comparator(
            SORT_COLUMN,
            Arc::new(|a: &TableRow, b: &TableRow| a.size.cmp(&b.size)),
        )
        .expect("one comparator per column");
        let descriptors = TableColumn::ALL
            .into_iter()
            .map(|(column, width)| descriptor(column, width))
            .collect::<Result<Vec<_>, _>>()
            .expect("RS-07's column widths are positive");
        let columns = Arc::new(
            InMemoryTableColumnSource::new(context, descriptors)
                .expect("RS-07's column keys are unique"),
        );
        Self {
            feed: Arc::new(UpsertFeed::new(Arc::clone(&data), rows)),
            chrome: ChromeHandles::new(),
            probe: HarnessProbe::new(T1_FRAMES),
            drive: Mutex::new(Drive::default()),
            inline_upserts,
            data,
            columns,
            config,
            runtime,
        }
    }

    fn table_readings(&self) -> TableReadings {
        self.feed.read_settled();
        let drive = self.drive.lock();
        TableReadings {
            upsert_caller_ns: distribution(&self.feed.caller_ns.lock()),
            upserts: self.feed.issued.load(Ordering::Acquire),
            upserts_failed: self.feed.failed.load(Ordering::Acquire),
            sort_intents: self.feed.sorts.load(Ordering::Acquire),
            sort_intents_rejected: self.feed.sorts_rejected.load(Ordering::Acquire),
            drag_cells_built: distribution(&drive.cells_built),
            drag_realized_cells: distribution(&drive.realized),
        }
    }

    /// Record the previous frame's grid work, for frames 1 to `DRAG_FRAMES`.
    ///
    /// Without a scrollbar track no drag runs, so nothing is recorded: the
    /// drag readings stay not captured instead of reading idle frames as a
    /// drag that built no cells.
    fn record_drag_work(&self, harness: &mut Harness, frame: u64) {
        if frame > DRAG_FRAMES || self.drive.lock().track.is_none() {
            return;
        }
        let Some(now) = grid_reading(harness) else {
            return;
        };
        let mut drive = self.drive.lock();
        if let Some(last) = drive.last_grid.replace(now)
            && frame > 0
        {
            drive.cells_built.push(now.built.saturating_sub(last.built));
            drive.realized.push(now.realized);
        }
    }

    fn drive_t1(&self, harness: &mut Harness, frame: u64) {
        self.record_drag_work(harness, frame);
        let (grid, track, epoch) = {
            let drive = self.drive.lock();
            (drive.grid, drive.track, drive.epoch)
        };
        match t1_phase(frame) {
            T1Phase::Drag(n) => {
                let Some(track) = track else {
                    return;
                };
                if n == 0 {
                    let (x, y) = thumb_drag_point(track, 0);
                    press_at(harness, true, x, y);
                }
                for step in n * DRAG_MOVES_PER_FRAME + 1..=(n + 1) * DRAG_MOVES_PER_FRAME {
                    let (x, y) = thumb_drag_point(track, step);
                    move_pointer(harness, x, y);
                }
                if n + 1 == DRAG_FRAMES {
                    let (x, y) = thumb_drag_point(track, DRAG_STEPS);
                    press_at(harness, false, x, y);
                }
            }
            T1Phase::Wheel(_) | T1Phase::Upsert(_) => {
                let (Some(grid), Some(epoch)) = (grid, epoch) else {
                    return;
                };
                let sample = frame - WHEEL_START;
                let script = FlingScript::new(FRAME_DT, FlingDirection::EarlierRows);
                let Some(phase) = script.phase(sample % script.samples()) else {
                    return;
                };
                let id = WheelSequenceId(1 + sample / script.samples());
                // Stamped on the run's 60 Hz virtual timeline: a tail sample
                // more than 50 ms after its direct end is dropped, and a debug
                // frame can take longer than that in real time.
                let stamped = epoch + frame_elapsed(frame);
                let timestamp = EventTimestamp {
                    instant: stamped,
                    received: stamped,
                    ..harness.next_timestamp()
                };
                let at = grid.center();
                wheel_sequence(harness, phase.event(id, at.x, at.y, timestamp));
            }
        }
    }

    fn drive_t2(&self, harness: &mut Harness, frame: u64) {
        if frame == 0 {
            return;
        }
        let Some(grid) = self.drive.lock().grid else {
            return;
        };
        let at = grid.center();
        scroll_at(harness, 0.0, -ROW_HEIGHT, at.x, at.y);
    }
}

impl Scene for Table100kScene {
    fn name(&self) -> &'static str {
        SceneId::Rs07.name()
    }

    fn size(&self) -> (f32, f32) {
        super::rs01_charts_live::LOGICAL_SIZE
    }

    fn scale_factor(&self) -> f32 {
        2.0
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let data: Arc<dyn TableDataSource<TableRow, u64, TableColumn>> = self.data.clone();
        let columns: Arc<dyn TableColumnSource<TableRow, TableColumn>> = self.columns.clone();
        let table = Table::new(data, columns)
            .row_height(RowHeight::uniform(ROW_HEIGHT).expect("a positive row height"))
            .scrollbar_visibility(ScrollbarVisibility::Always)
            .fill_width()
            .fill_height();
        let filters = HStack::new((
            TextView::new("All"),
            TextView::new("Equities"),
            TextView::new("Options"),
            TextView::new("Futures"),
        ))
        .spacing(12.0);
        let pane = VStack::new((TextView::new("Positions"), filters, table))
            .spacing(4.0)
            .fill_width()
            .fill_height();
        chrome::workspace(Box::new(pane), &self.chrome, &self.config.weights)
    }

    fn tick(&self, frame: u64) {
        if self.config.tier == Tier::T1
            && let T1Phase::Upsert(sample) = t1_phase(frame)
        {
            self.feed.catch_up(frame_elapsed(sample));
            if self.inline_upserts {
                self.data.drain_worker_inline();
            }
        }
    }

    fn after_warmup(&self, harness: &mut Harness) {
        self.probe.after_warmup(harness);
        let grid = bounds_of_first::<VirtualGridElement>(harness);
        let track = scrollbar_track(harness);
        let mut drive = self.drive.lock();
        drive.grid = grid;
        drive.track = track;
        drive.epoch = Some(harness.now());
    }

    fn drive_input(&self, harness: &mut Harness, frame: u64) {
        self.probe.before_frame(harness, frame);
        match self.config.tier {
            Tier::T1 => self.drive_t1(harness, frame),
            Tier::T2 => self.drive_t2(harness, frame),
            Tier::T1Cold | Tier::T3 => {}
        }
    }
}

impl CanaryScene for Table100kScene {
    fn id(&self) -> SceneId {
        SceneId::Rs07
    }

    fn config(&self) -> &SceneConfig {
        &self.config
    }

    fn frames(&self) -> u64 {
        if self.config.tier == Tier::T2 {
            T2_FRAMES
        } else {
            T1_FRAMES
        }
    }

    fn frame_class(&self, frame: u64) -> FramePopulation {
        match self.config.tier {
            Tier::T2 if frame == 0 => FramePopulation::FirstFrame,
            Tier::T2 => FramePopulation::TableFull,
            Tier::T3 => self
                .config
                .script
                .map_or(FramePopulation::Wheel, T3Script::class),
            Tier::T1 | Tier::T1Cold => match t1_phase(frame) {
                T1Phase::Drag(_) => FramePopulation::ThumbDrag,
                T1Phase::Wheel(_) => FramePopulation::Wheel,
                T1Phase::Upsert(_) => FramePopulation::Upsert,
            },
        }
    }

    fn readings(&self) -> ReplicaReadings {
        let mut readings = self.probe.readings();
        readings.table = Metric::Measured(self.table_readings());
        readings
    }

    fn t3_scripts(&self) -> &'static [T3Script] {
        &RS07_SCRIPTS
    }

    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        if self.config.script == Some(T3Script::TableUpserts) {
            vec![Arc::clone(&self.feed) as Arc<dyn LiveStimulus>]
        } else {
            Vec::new()
        }
    }

    fn pointer_region(&self) -> Option<Rect> {
        self.drive.lock().grid
    }

    fn drag_track(&self) -> Option<Rect> {
        self.drive.lock().track
    }
}

#[cfg(test)]
mod tests {
    use kui_table::{DataChangeKind, TableChangeSet};

    use super::*;
    use crate::weights::ReplicaWeights;

    fn weights() -> ReplicaWeights {
        ReplicaWeights {
            table_rows: 1_000,
            ..ReplicaWeights::default()
        }
    }

    fn scene(tier: Tier) -> Table100kScene {
        Table100kScene::new(SceneConfig {
            tier,
            script: None,
            weights: weights(),
        })
    }

    #[test]
    fn the_t1_run_drags_then_flings_then_upserts() {
        assert_eq!(
            (DRAG_STEPS, DRAG_MOVES_PER_FRAME, DRAG_FRAMES),
            (600, 2, 300)
        );
        assert_eq!((WHEEL_START, UPSERT_START, T1_FRAMES), (300, 900, 1_140));
        for (frame, phase) in [
            (0, T1Phase::Drag(0)),
            (299, T1Phase::Drag(299)),
            (300, T1Phase::Wheel(0)),
            (899, T1Phase::Wheel(599)),
            (900, T1Phase::Upsert(0)),
            (1_139, T1Phase::Upsert(239)),
        ] {
            assert_eq!(t1_phase(frame), phase, "frame {frame}");
        }
        let t1 = scene(Tier::T1);
        assert_eq!(t1.frames(), T1_FRAMES);
        for (frame, class) in [
            (0, FramePopulation::ThumbDrag),
            (299, FramePopulation::ThumbDrag),
            (300, FramePopulation::Wheel),
            (899, FramePopulation::Wheel),
            (900, FramePopulation::Upsert),
            (1_139, FramePopulation::Upsert),
        ] {
            assert_eq!(t1.frame_class(frame), class, "frame {frame}");
        }
        let t2 = scene(Tier::T2);
        assert_eq!(t2.frames(), T2_FRAMES);
        assert_eq!(t2.frame_class(0), FramePopulation::FirstFrame);
        assert_eq!(t2.frame_class(1), FramePopulation::TableFull);
    }

    #[test]
    fn one_t1_fling_fills_its_frames() {
        let script = FlingScript::new(FRAME_DT, FlingDirection::EarlierRows);
        assert_eq!(script.samples(), FLING_FRAMES);
    }

    /// Wait (on the test thread) until every intent the feed issued has
    /// settled, so a sort is never admitted while the previous one is
    /// pending.
    fn settle(feed: &UpsertFeed) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            feed.read_settled();
            if feed.unsettled.lock().is_empty() {
                return;
            }
            assert!(Instant::now() < deadline, "the feed's intents settle");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn the_feed_upserts_twenty_times_a_second_and_sorts_every_fortieth() {
        let t1 = scene(Tier::T1);
        for frame in UPSERT_START..T1_FRAMES {
            t1.tick(frame);
            settle(&t1.feed);
        }
        let readings = t1.readings();
        let table = readings.table.measured().expect("RS-07 measures its table");
        assert_eq!((table.upserts, table.upserts_failed), (80, 0));
        assert_eq!((table.sort_intents, table.sort_intents_rejected), (2, 0));
        assert_eq!(
            table
                .upsert_caller_ns
                .measured()
                .map(|caller| caller.samples),
            Some(80)
        );
        assert!(!table.drag_cells_built.is_measured(), "no drag ran");
    }

    /// A settled intent leaves the feed's list; one that did not commit
    /// counts as dropped on its own kind's counter. A pending one stays.
    #[test]
    fn a_settled_intent_that_did_not_commit_counts_as_dropped() {
        let t1 = scene(Tier::T1);
        let feed = &t1.feed;
        let by = IntentToken::fresh().expect("a fresh token");
        let rejected = IntentState::Rejected {
            error: TableDataError::invalid("refused"),
        };
        let (_settler, pending) = IntentCompletion::channel();
        feed.unsettled.lock().extend([
            (
                Issued::Upsert,
                IntentCompletion::resolved(IntentState::Committed),
            ),
            (
                Issued::Upsert,
                IntentCompletion::resolved(IntentState::Superseded { by }),
            ),
            (Issued::Upsert, IntentCompletion::resolved(rejected.clone())),
            (Issued::Sort, IntentCompletion::resolved(rejected)),
            (
                Issued::Sort,
                IntentCompletion::resolved(IntentState::Committed),
            ),
            (Issued::Sort, pending),
        ]);
        feed.read_settled();
        assert_eq!(
            (
                feed.failed.load(Ordering::Acquire),
                feed.sorts_rejected.load(Ordering::Acquire)
            ),
            (2, 1)
        );
        assert_eq!(feed.unsettled.lock().len(), 1, "the pending intent stays");
    }

    /// The feed hands the source only the rows `touch` changed, so the
    /// source publishes those display rows and never the whole display.
    #[test]
    fn an_upsert_publishes_only_the_rows_it_touched() {
        let t1 = scene(Tier::T1);
        let published = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&published);
        let _subscription = t1
            .data
            .subscribe_and_snapshot(Arc::new(move |change| {
                if let TableChangeSet::Data(change) = change {
                    recorded.lock().push(change.kind);
                }
            }))
            .expect("RS-07's source takes a listener")
            .subscription;
        t1.feed.upsert_once();
        let deadline = Instant::now() + Duration::from_secs(5);
        while published.lock().is_empty() {
            assert!(Instant::now() < deadline, "the upsert publishes");
            std::thread::sleep(Duration::from_millis(1));
        }
        let kinds = published.lock().clone();
        let [DataChangeKind::Rows(ranges)] = kinds.as_slice() else {
            panic!("one value-only upsert publishes one Rows change: {kinds:?}");
        };
        // Upsert 1 touches rows 1, 21, 41, ...; unsorted, display row i is
        // row i.
        let rows: Vec<u64> = ranges
            .iter()
            .flat_map(|range| range.start().get()..range.end_exclusive().get())
            .collect();
        assert!(
            !rows.is_empty() && rows.iter().all(|row| row % UPSERT_STRIDE as u64 == 1),
            "only touched rows publish: {rows:?}"
        );
    }

    #[test]
    fn an_upsert_touches_one_row_in_twenty() {
        let mut rows = synthetic_rows(1_000);
        let before = rows.clone();
        let changed = touch(&mut rows, 7);
        assert_eq!(changed.len(), 50);
        assert!(changed.iter().all(|index| index % UPSERT_STRIDE == 7));
        let differing = rows
            .iter()
            .zip(&before)
            .filter(|(now, was)| now != was)
            .count();
        assert!(differing > 0 && differing <= changed.len(), "{differing}");
        assert!(
            rows.iter()
                .zip(&before)
                .all(|(now, was)| now.id == was.id && now.symbol == was.symbol),
            "keys and symbols never change"
        );
    }

    #[test]
    fn cells_format_each_column() {
        let row = TableRow {
            id: 42,
            symbol: Arc::from("S000042"),
            last_cents: 12_345,
            size: 300,
            change_bp: -5,
            venue: Arc::from("XNAS"),
        };
        assert_eq!(cell_text(&row, TableColumn::Last), "123.45");
        assert_eq!(cell_text(&row, TableColumn::Change), "-0.05%");
        assert_eq!(cell_text(&row, TableColumn::Id), "42");
    }

    #[test]
    fn the_scene_serves_the_three_table_scripts() {
        let t1 = scene(Tier::T1);
        assert_eq!(
            t1.t3_scripts(),
            &[
                T3Script::TableWheel,
                T3Script::TableThumbDrag,
                T3Script::TableUpserts
            ]
        );
        let upserts = Table100kScene::new(SceneConfig::t3(T3Script::TableUpserts, weights()));
        assert_eq!(
            upserts.live_stimuli().len(),
            1,
            "the feed runs on its own thread"
        );
        let wheel = Table100kScene::new(SceneConfig::t3(T3Script::TableWheel, weights()));
        assert!(wheel.live_stimuli().is_empty());
        assert_eq!(wheel.frame_class(0), FramePopulation::Wheel);
    }

    #[test]
    fn drag_frames_without_a_track_record_no_drag_work() {
        let scene = Arc::new(scene(Tier::T1));
        let factory = Arc::clone(&scene);
        let (width, height) = scene.size();
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(width, height)
            .scale_factor(scene.scale_factor())
            .build(move || factory.root_blueprint());
        harness.pump_until_idle();
        scene.after_warmup(&mut harness);
        assert!(scene.pointer_region().is_some(), "the grid was found");
        scene.drive.lock().track = None;
        for frame in 0..=DRAG_FRAMES {
            scene.drive_input(&mut harness, frame);
            harness.advance_time(FRAME_DT);
            harness.pump();
        }
        let readings = scene.readings();
        let table = readings.table.measured().expect("RS-07 measures its table");
        assert!(
            !table.drag_cells_built.is_measured(),
            "no drag ran: {:?}",
            table.drag_cells_built
        );
        assert!(!table.drag_realized_cells.is_measured());
    }

    #[test]
    fn the_thumb_drag_spans_the_track() {
        let track = Rect::from_xywh(100.0, 50.0, 12.0, 816.0);
        assert_eq!(thumb_drag_point(track, 0), (110.0, 50.0 + THUMB_GRAB));
        assert_eq!(
            thumb_drag_point(track, DRAG_STEPS),
            (110.0, 50.0 + 816.0 - THUMB_GRAB)
        );
    }
}
