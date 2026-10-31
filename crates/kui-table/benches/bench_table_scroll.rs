//! Canonical source-backed Table 2D virtualization performance gates.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui::RectView;
use kui::alloc_counter::SystemCountingAllocator;
use kui::component::primitives::TextView;
use kui::component::{AnyElement, AnyView, DirtyKind, Element, EventTimestamp, InputEvent};
use kui::composites::{
    AxisMeasurement, AxisPosition, AxisRange, CellRange, GridPosition, ScrollPhysics,
    ScrollbarVisibility, TableIndex, VirtualGridElement,
};
use kui::input::{Modifiers, MouseButton};
use kui::interaction::{ElementId, SessionRouting};
use kui::layout::{Rect, Size};
use kui::lifecycle::RuntimeContext;
use kui_table::{
    ColumnCapabilities, ColumnResizeBounds, ColumnWidth, DataRevisions, InMemoryTableColumnSource,
    InMemoryTableDataSource, IntentState, IntentToken, JitterSource, LoadedTile,
    PatternedTableColumnClass, PatternedTableColumnSource, ReorderRequest, ResizeRequest,
    RowHeight, SelectionRevisions, SortDirection, SortRequest, SyntheticTableColumnSource,
    SyntheticTableDataSource, Table, TableClock, TableColumnDescriptor, TableColumnSnapshot,
    TableColumnSource, TableDataError, TableDataSnapshot, TableDataSource, TableDelayFuture,
    TableDemandPin, TableDiagnosticsSnapshot, TableElement, TableLoadState,
    TableSelectionController, TableTileLoader, TileCompletionGate, TileLoadFuture, TileRequest,
    TileRequestBatch, TileShape, TiledSourceConfig, TiledTableDataSource,
};
use kui_test::Harness;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

#[path = "../../kui/benches/common/mod.rs"]
mod common;

use common::{BenchIterationPhase, iter_custom_with_fixed_alloc_sample};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

const ROWS: u64 = 1_000_000_000;
const COLUMNS: u64 = 1_000_000_000;
const ROW_HEIGHT: f64 = 24.0;
const COLUMN_WIDTH: f64 = 80.0;
const VIEWPORT: Size = Size::new(800.0, 600.0);
const ALLOCATION_SAMPLE_ITERS: u64 = 128;
const DEFAULT_SCROLLBAR_THUMB_EXTENT: f32 = 24.0;
const COLUMN_PROJECTION_OVERSCAN_CELLS: u64 = 4;
/// First ids of the two whole-window churn rows, far above anything the
/// process mints before them, so each row mints the same ids in a timed run,
/// a `--test` run and a filtered run (see `FIXED_SAMPLE_WARMUP_ITERS` in
/// `common`). The id counter only moves forward, so the row that runs later
/// starts higher.
const ACTIVE_SCROLLBAR_DRAG_FIRST_ID: u64 = 1 << 40;
const DEEP_JUMP_FIRST_ID: u64 = 2 << 40;

struct TableBenchHarness {
    harness: Harness,
    root_factory_runs: Arc<AtomicU64>,
}

impl TableBenchHarness {
    fn assert_root_retained(&mut self, workload: &str) {
        assert_eq!(
            self.root_factory_runs.load(Ordering::Relaxed),
            1,
            "{workload}: operation reached the declarative root factory",
        );
        assert_eq!(
            self.harness.container_mut().a11y_tree_build_invocations(),
            0,
            "{workload}: benchmark activated the full accessibility-tree adapter",
        );
    }
}

#[derive(Debug)]
struct GridSnapshot {
    table: TableDiagnosticsSnapshot,
    auxiliary_children: Vec<ElementId>,
}

fn table(
    rows: u64,
    columns: u64,
    selection: Option<Arc<TableSelectionController<u64>>>,
) -> Table<Arc<str>, u64, u64> {
    let data: Arc<dyn TableDataSource<Arc<str>, u64, u64>> = Arc::new(
        SyntheticTableDataSource::new(TableIndex::new(rows), Arc::<str>::from("cell"), |row| {
            row.get()
        }),
    );
    let width = ColumnWidth::fixed(COLUMN_WIDTH).unwrap();
    let columns = Arc::new(
        SyntheticTableColumnSource::new(TableIndex::new(columns), width, move |column| {
            let label: Arc<str> = Arc::from(format!("Column {}", column.get()));
            let header_label = Arc::clone(&label);
            TableColumnDescriptor::custom(
                column.get(),
                label,
                width,
                ColumnCapabilities::default(),
                Arc::new(move |_| {
                    Box::new(TextView::new(header_label.to_string())) as Box<dyn AnyView>
                }),
                Arc::new(|_| {
                    Box::new(RectView::new().size(COLUMN_WIDTH as f32, ROW_HEIGHT as f32))
                        as Box<dyn AnyView>
                }),
                Arc::new(|input: &Arc<str>| Arc::clone(input)),
            )
        })
        .unwrap(),
    );
    let columns: Arc<dyn TableColumnSource<Arc<str>, u64>> = columns;
    let mut table = Table::new(data, columns)
        .row_height(RowHeight::uniform(ROW_HEIGHT).unwrap())
        .frozen_columns(TableIndex::new(1))
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Always);
    if let Some(selection) = selection {
        table = table.selection_controller(selection);
    }
    table
}

fn use_production_accessibility_state(harness: &mut Harness) {
    // Real windows start with the AccessKit activation latch disabled and
    // enable it only when assistive technology connects. The offscreen test
    // harness defaults to active so accessibility assertions work without a
    // platform callback; canonical frame benchmarks must match the windowed
    // production state instead of rebuilding a full accessibility tree.
    harness
        .container_mut()
        .set_accessibility_activation(Arc::new(AtomicBool::new(false)));
}

fn harness(
    rows: u64,
    columns: u64,
    selection: Option<Arc<TableSelectionController<u64>>>,
) -> TableBenchHarness {
    let root_factory_runs = Arc::new(AtomicU64::new(0));
    let observed_root_factory_runs = Arc::clone(&root_factory_runs);
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT.width, VIEWPORT.height)
        .record_dispatch(false)
        .build(move || -> Box<dyn AnyView> {
            observed_root_factory_runs.fetch_add(1, Ordering::Relaxed);
            Box::new(table(rows, columns, selection.clone()))
        });
    use_production_accessibility_state(&mut harness);
    harness.pump_until_idle();
    TableBenchHarness {
        harness,
        root_factory_runs,
    }
}

struct InMemoryOperationHarness {
    _runtime: tokio::runtime::Runtime,
    columns: Arc<InMemoryTableColumnSource<Arc<str>, u64>>,
    table: TableBenchHarness,
    next_token: u64,
}

impl InMemoryOperationHarness {
    fn new() -> Self {
        const RESIDENT_COLUMNS: u64 = 1_000;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let width = ColumnWidth::fixed(COLUMN_WIDTH).unwrap();
        let capabilities = ColumnCapabilities {
            resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
            reorderable: true,
            ..ColumnCapabilities::default()
        };
        let descriptors = (0..RESIDENT_COLUMNS)
            .map(|column| {
                TableColumnDescriptor::text(column, format!("Column {column}"), width, capabilities)
            })
            .collect();
        let columns = Arc::new(
            InMemoryTableColumnSource::new(
                RuntimeContext::new(runtime.handle().clone()),
                descriptors,
            )
            .unwrap(),
        );
        let data: Arc<dyn TableDataSource<Arc<str>, u64, u64>> =
            Arc::new(SyntheticTableDataSource::new(
                TableIndex::new(1_000_000),
                Arc::<str>::from("cell"),
                |row| row.get(),
            ));
        let trait_columns: Arc<dyn TableColumnSource<Arc<str>, u64>> = columns.clone();
        let root_factory_runs = Arc::new(AtomicU64::new(0));
        let observed_root_factory_runs = Arc::clone(&root_factory_runs);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(VIEWPORT.width, VIEWPORT.height)
            .record_dispatch(false)
            .build(move || -> Box<dyn AnyView> {
                observed_root_factory_runs.fetch_add(1, Ordering::Relaxed);
                Box::new(
                    Table::new(Arc::clone(&data), Arc::clone(&trait_columns))
                        .row_height(RowHeight::uniform(ROW_HEIGHT).unwrap())
                        .physics(ScrollPhysics::disabled())
                        .scrollbar_visibility(ScrollbarVisibility::Hidden),
                )
            });
        use_production_accessibility_state(&mut harness);
        harness.pump();
        Self {
            _runtime: runtime,
            columns,
            table: TableBenchHarness {
                harness,
                root_factory_runs,
            },
            next_token: 1,
        }
    }

    fn token(&mut self) -> IntentToken {
        let token = IntentToken::new(self.next_token).unwrap();
        self.next_token = self.next_token.checked_add(1).unwrap();
        token
    }

    fn column_revisions(&self) -> kui_table::ColumnRevisions {
        self.columns.snapshot().revisions()
    }

    fn resize(&self, token: IntentToken, width: f64) {
        let _ = self.columns.request_resize(ResizeRequest {
            token,
            column: 0,
            width,
        });
    }

    fn reorder(&self, token: IntentToken, before: Option<u64>) {
        let _ = self.columns.request_reorder(ReorderRequest {
            token,
            column: 0,
            before,
        });
    }
}

/// A row of the upsert benches: sorted on `sort_key`, shown as its
/// `payload` in every column. Payloads stay eight digits, so every upsert
/// changes a value without changing the text's length.
#[derive(Clone, Debug, PartialEq)]
struct UpsertRow {
    sort_key: u64,
    payload: u64,
}

impl std::fmt::Display for UpsertRow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.payload)
    }
}

const UPSERT_ROWS: u64 = 100_000;
/// The keys one upsert bench frame changes.
type UpsertKeys = fn(u64) -> Vec<u64>;
const UPSERT_COLUMNS: u64 = 6;
const FIRST_PAYLOAD: u64 = 10_000_000;

/// A 100k-row in-memory source sorted on its key, mounted in a table. The
/// worker is paused: each measured upsert runs its job on the bench thread
/// (`drain_worker_inline`), where the allocator counts it.
struct InMemoryUpsertHarness {
    _runtime: tokio::runtime::Runtime,
    data: Arc<InMemoryTableDataSource<UpsertRow, u64, u64>>,
    table: TableBenchHarness,
    next_payload: u64,
}

impl InMemoryUpsertHarness {
    fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let context = RuntimeContext::new(runtime.handle().clone());
        let data = Arc::new(
            InMemoryTableDataSource::new_with_paused_worker(
                context.clone(),
                (0..UPSERT_ROWS)
                    .map(|key| {
                        let row = UpsertRow {
                            sort_key: key,
                            payload: FIRST_PAYLOAD + key,
                        };
                        (key, row)
                    })
                    .collect(),
            )
            .unwrap(),
        );
        data.register_comparator(
            0,
            Arc::new(|left: &UpsertRow, right: &UpsertRow| left.sort_key.cmp(&right.sort_key)),
        )
        .unwrap();
        let sort = data.request_sort(SortRequest::single(
            0,
            SortDirection::Ascending,
            IntentToken::fresh().unwrap(),
        ));
        data.drain_worker_inline();
        assert_eq!(sort.completion().unwrap().state(), IntentState::Committed);
        let width = ColumnWidth::fixed(COLUMN_WIDTH).unwrap();
        let descriptors = (0..UPSERT_COLUMNS)
            .map(|column| {
                TableColumnDescriptor::text(
                    column,
                    format!("Column {column}"),
                    width,
                    ColumnCapabilities::default(),
                )
            })
            .collect();
        let columns: Arc<dyn TableColumnSource<UpsertRow, u64>> =
            Arc::new(InMemoryTableColumnSource::new(context, descriptors).unwrap());
        let trait_data: Arc<dyn TableDataSource<UpsertRow, u64, u64>> = data.clone();
        let root_factory_runs = Arc::new(AtomicU64::new(0));
        let observed_root_factory_runs = Arc::clone(&root_factory_runs);
        let mut harness = Harness::builder()
            .size(VIEWPORT.width, VIEWPORT.height)
            .record_dispatch(false)
            .build(move || -> Box<dyn AnyView> {
                observed_root_factory_runs.fetch_add(1, Ordering::Relaxed);
                Box::new(
                    Table::new(Arc::clone(&trait_data), Arc::clone(&columns))
                        .row_height(RowHeight::uniform(ROW_HEIGHT).unwrap())
                        .physics(ScrollPhysics::disabled())
                        .scrollbar_visibility(ScrollbarVisibility::Hidden),
                )
            });
        use_production_accessibility_state(&mut harness);
        harness.pump();
        Self {
            _runtime: runtime,
            data,
            table: TableBenchHarness {
                harness,
                root_factory_runs,
            },
            next_payload: FIRST_PAYLOAD + UPSERT_ROWS,
        }
    }

    /// New payloads for `keys`, each different from every earlier one.
    fn next_rows(&mut self, keys: impl IntoIterator<Item = u64>) -> Vec<(u64, UpsertRow)> {
        keys.into_iter()
            .map(|key| {
                self.next_payload += 1;
                let row = UpsertRow {
                    sort_key: key,
                    payload: self.next_payload,
                };
                (key, row)
            })
            .collect()
    }

    /// The measured work: admit the upsert, run its job, pump one frame.
    fn upsert_and_pump(&mut self, rows: Vec<(u64, UpsertRow)>) {
        let receipt = self.data.upsert(IntentToken::fresh().unwrap(), rows);
        self.data.drain_worker_inline();
        debug_assert_eq!(
            receipt.completion().unwrap().state(),
            IntentState::Committed
        );
        self.table.harness.pump();
    }

    fn revisions(&self) -> DataRevisions {
        self.data.snapshot().revisions()
    }
}

struct NonuniformBenchHarness {
    _runtime: tokio::runtime::Runtime,
    table: TableBenchHarness,
}

impl NonuniformBenchHarness {
    fn new(rows: u64, columns: u64) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let classes = (0..256)
            .map(|slot| {
                let width = match slot % 3 {
                    0 => ColumnWidth::fixed(64.0 + (slot % 5) as f64 * 8.0).unwrap(),
                    1 => ColumnWidth::flex(1.0 + (slot % 4) as f64, 48.0 + (slot % 7) as f64 * 6.0)
                        .unwrap(),
                    _ => ColumnWidth::intrinsic(
                        56.0 + (slot % 6) as f64 * 5.0,
                        256.0 + (slot % 4) as f64 * 16.0,
                    )
                    .unwrap(),
                };
                PatternedTableColumnClass::new(
                    width,
                    |index| index.get(),
                    move |index, key| {
                        TableColumnDescriptor::text(
                            *key,
                            format!("Pattern {slot} column {}", index.get()),
                            width,
                            ColumnCapabilities::default(),
                        )
                    },
                )
            })
            .collect();
        let columns: Arc<dyn TableColumnSource<Arc<str>, u64>> = Arc::new(
            PatternedTableColumnSource::new(
                RuntimeContext::new(runtime.handle().clone()),
                TableIndex::new(columns),
                classes,
            )
            .unwrap(),
        );
        let data: Arc<dyn TableDataSource<Arc<str>, u64, u64>> = Arc::new(
            SyntheticTableDataSource::new(TableIndex::new(rows), Arc::<str>::from("cell"), |row| {
                row.get()
            }),
        );
        let root_factory_runs = Arc::new(AtomicU64::new(0));
        let observed_root_factory_runs = Arc::clone(&root_factory_runs);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(VIEWPORT.width, VIEWPORT.height)
            .record_dispatch(false)
            .build(move || -> Box<dyn AnyView> {
                observed_root_factory_runs.fetch_add(1, Ordering::Relaxed);
                Box::new(
                    Table::new(Arc::clone(&data), Arc::clone(&columns))
                        .row_height(RowHeight::estimated(ROW_HEIGHT).unwrap())
                        .physics(ScrollPhysics::disabled())
                        .scrollbar_visibility(ScrollbarVisibility::Hidden),
                )
            });
        use_production_accessibility_state(&mut harness);
        harness.pump();
        publish_row_measurements(
            &mut harness,
            &[(30, 18.0), (31, 31.0), (32, 27.0), (33, 40.0)],
        );
        set_table_position(&mut harness, exact_table_position(50, 50));
        harness.pump();
        Self {
            _runtime: runtime,
            table: TableBenchHarness {
                harness,
                root_factory_runs,
            },
        }
    }
}

struct ImmediateClock;

impl TableClock for ImmediateClock {
    fn now(&self) -> Instant {
        static NOW: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *NOW.get_or_init(Instant::now)
    }

    fn delay_until(&self, _deadline: Instant) -> TableDelayFuture {
        Box::pin(async {})
    }
}

struct ZeroJitter;

impl JitterSource for ZeroJitter {
    fn sample_unit(&self) -> f64 {
        0.0
    }
}

type TileLoadResult = Result<Vec<LoadedTile<String, u64, u64>>, TableDataError>;

struct PendingTileBatch {
    batch: TileRequestBatch<u64>,
    respond: oneshot::Sender<TileLoadResult>,
}

struct ControlledTileLoader {
    starts: mpsc::Sender<PendingTileBatch>,
}

impl TableTileLoader<String, u64, u64> for ControlledTileLoader {
    fn load(
        &self,
        batch: TileRequestBatch<u64>,
        cancellation: CancellationToken,
    ) -> TileLoadFuture<String, u64, u64> {
        let starts = self.starts.clone();
        Box::pin(async move {
            let (respond, response) = oneshot::channel();
            starts
                .send(PendingTileBatch { batch, respond })
                .await
                .map_err(|_| TableDataError::invalid("benchmark tile loader disconnected"))?;
            tokio::select! {
                () = cancellation.cancelled() => {
                    Err(TableDataError::retryable("benchmark tile request canceled"))
                }
                result = response => result.map_err(|_| {
                    TableDataError::invalid("benchmark tile response dropped")
                })?,
            }
        })
    }
}

fn loaded_tile(request: &TileRequest<u64>) -> LoadedTile<String, u64, u64> {
    let row_keys = (request.rows.start().get()..request.rows.end_exclusive().get())
        .map(TableLoadState::Ready)
        .collect::<Vec<_>>()
        .into();
    let columns: Arc<[u64]> = request
        .key
        .columns
        .iter()
        .map(|(_, key)| *key)
        .collect::<Vec<_>>()
        .into();
    let mut cells = Vec::new();
    for row in request.rows.start().get()..request.rows.end_exclusive().get() {
        for column in columns.iter() {
            cells.push(TableLoadState::Ready(format!("tile:{row}:{column}")));
        }
    }
    let declared_payload_bytes = cells
        .iter()
        .map(|cell| match cell {
            TableLoadState::Ready(value) | TableLoadState::Stale(value) => value.capacity(),
            _ => 0,
        })
        .sum();
    LoadedTile {
        key: request.key.clone(),
        attempt_generation: request.attempt_generation,
        rows: request.rows,
        row_keys,
        columns,
        cells: cells.into(),
        declared_payload_bytes,
    }
}

struct TilePublicationBefore {
    table: TableDiagnosticsSnapshot,
    revisions: DataRevisions,
    completion_steps: u64,
}

struct TiledBenchHarness {
    runtime: tokio::runtime::Runtime,
    source: Arc<TiledTableDataSource<String, u64, u64>>,
    starts: mpsc::Receiver<PendingTileBatch>,
    table: TableBenchHarness,
    /// Holds each real completion before validation until the measured
    /// publication releases it. It is allocated once with the source, so the
    /// handshake allocates and frees nothing per publication.
    completion_gate: TileCompletionGate,
    prepared: bool,
    /// The snapshot the prepared publication retires. The Table and the tile
    /// worker both release it during the measured publication, in either
    /// order, and whichever releases it last frees it on its own thread.
    /// Holding it until the next Prepare keeps that free out of the sample.
    retired_snapshot: Option<Arc<dyn TableDataSnapshot<String, u64, u64>>>,
    /// The demand state the measured frame's demand publish retires. The
    /// Table and the source's demand relay release it in either order, so it
    /// is held until the next Prepare for the same reason.
    retired_demand: Option<TableDemandPin>,
    next_row: u64,
    publication_before: Option<TilePublicationBefore>,
    validated_publications: u64,
    intersecting_reconciles: u64,
    max_completion_steps: u64,
}

impl TiledBenchHarness {
    fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (starts_tx, starts) = mpsc::channel(8);
        let mut config = TiledSourceConfig {
            shape: TileShape::new(128, 1).unwrap(),
            ..TiledSourceConfig::default()
        };
        config.max_tiles = 4;
        config.max_in_flight = 1;
        config.max_queued = 8;
        config.max_batch_tiles = 1;
        config.max_retries = 0;
        let max_completion_steps = u64::try_from(config.max_work_units_per_turn)
            .expect("tile worker turn budget fits u64");
        let source = Arc::new(
            TiledTableDataSource::new(
                TableIndex::new(ROWS),
                DataRevisions::default(),
                1,
                RuntimeContext::new(runtime.handle().clone()),
                Arc::new(ControlledTileLoader { starts: starts_tx }),
                Arc::new(ImmediateClock),
                Arc::new(ZeroJitter),
                config,
            )
            .unwrap(),
        );
        let width = ColumnWidth::fixed(COLUMN_WIDTH).unwrap();
        let columns: Arc<dyn TableColumnSource<String, u64>> = Arc::new(
            InMemoryTableColumnSource::new(
                RuntimeContext::new(runtime.handle().clone()),
                vec![TableColumnDescriptor::text(
                    0,
                    "Column 0",
                    width,
                    ColumnCapabilities::default(),
                )],
            )
            .unwrap(),
        );
        let data: Arc<dyn TableDataSource<String, u64, u64>> = source.clone();
        let root_factory_runs = Arc::new(AtomicU64::new(0));
        let observed_root_factory_runs = Arc::clone(&root_factory_runs);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(VIEWPORT.width, VIEWPORT.height)
            .record_dispatch(false)
            .build(move || -> Box<dyn AnyView> {
                observed_root_factory_runs.fetch_add(1, Ordering::Relaxed);
                Box::new(
                    Table::new(Arc::clone(&data), Arc::clone(&columns))
                        .row_height(RowHeight::uniform(ROW_HEIGHT).unwrap())
                        .physics(ScrollPhysics::disabled())
                        .scrollbar_visibility(ScrollbarVisibility::Hidden),
                )
            });
        use_production_accessibility_state(&mut harness);
        harness.pump();
        let completion_gate = source.tile_completion_gate();
        Self {
            runtime,
            source,
            starts,
            table: TableBenchHarness {
                harness,
                root_factory_runs,
            },
            completion_gate,
            prepared: false,
            retired_snapshot: None,
            retired_demand: None,
            next_row: 0,
            publication_before: None,
            validated_publications: 0,
            intersecting_reconciles: 0,
            max_completion_steps,
        }
    }

    /// Wait until the source's demand relay has forwarded the Table's latest
    /// published demand into the worker mailbox.
    ///
    /// Every Table layout publishes a fresh demand epoch into a latest-value
    /// lease, and the relay forwards only the newest one: when a later epoch
    /// lands after the relay woke for an earlier one but before it forwarded
    /// it, `mailbox_coalesces` counts the superseded epoch. This harness
    /// drives frames back to back, so a descheduled relay thread (a loaded
    /// machine is enough) coalesces one frame's demand into the next.
    /// Ordering each publication after the relay makes the serialized,
    /// no-coalesce contract deterministic. It never runs in the measured
    /// phase.
    fn wait_for_demand_relay(&mut self) {
        let published = table_published_demand_epoch(&mut self.table.harness);
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let relayed = self.source.relayed_demand_epoch_for_test();
            if relayed == published {
                return;
            }
            assert!(
                relayed < published && Instant::now() < deadline,
                "tile_publication: demand relay forwarded epoch {relayed}, \
                 not published epoch {published}, within one second",
            );
            std::thread::yield_now();
        }
    }

    fn prepare(&mut self) {
        self.retired_snapshot = None;
        self.retired_demand = None;
        self.validate_last_publication();
        assert!(!self.prepared);
        // Forward the previous measured frame's demand before this iteration
        // publishes the next epoch.
        self.wait_for_demand_relay();
        set_table_position(
            &mut self.table.harness,
            GridPosition {
                rows: kui::composites::AxisPosition::new(TableIndex::new(self.next_row), 0.0)
                    .unwrap(),
                columns: kui::composites::AxisPosition::START,
            },
        );
        self.table.harness.pump();
        self.wait_for_demand_relay();
        self.next_row = (self.next_row + 128) % (128 * 16);

        let pending = self
            .runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(1), self.starts.recv()).await
            })
            .expect("benchmark tile loader must start within one second")
            .expect("benchmark tile loader disconnected");
        // Demand planning publishes the loading-state transition before the
        // loader batch starts. Consume that untimed source dirt now so the
        // measured completion pump owns only the prepared intersecting tile
        // publication, never a stale planning reset from setup.
        self.table.harness.pump();
        // Forward this frame's demand before the measured completion frame
        // publishes the next epoch.
        self.wait_for_demand_relay();
        self.completion_gate.arm().unwrap();
        let tiles = pending
            .batch
            .requests
            .iter()
            .map(loaded_tile)
            .collect::<Vec<_>>();
        assert!(
            pending.respond.send(Ok(tiles)).is_ok(),
            "benchmark tile worker must retain its response receiver",
        );
        self.runtime
            .block_on(self.completion_gate.wait_until_prepared())
            .unwrap();
        self.publication_before = Some(TilePublicationBefore {
            table: grid_snapshot(&mut self.table.harness).table,
            revisions: self.source.snapshot().revisions(),
            completion_steps: self.source.diagnostics().completion_steps,
        });
        self.prepared = true;
        self.retired_snapshot = Some(self.source.snapshot());
        self.retired_demand = Some(table_published_demand_pin(&mut self.table.harness));
    }

    fn publish(&mut self) {
        if !std::mem::take(&mut self.prepared) {
            return;
        }
        let _ = self
            .runtime
            .block_on(self.completion_gate.publish_and_wait());
        // Completion validation, snapshot publication, and dirty delivery are
        // now settled; one production-equivalent Table frame consumes them.
        self.table.harness.pump();
    }

    fn validate_last_publication(&mut self) {
        let Some(before) = self.publication_before.take() else {
            return;
        };
        assert!(!self.prepared);
        let diagnostics = self.source.diagnostics();
        let completion_steps = diagnostics
            .completion_steps
            .saturating_sub(before.completion_steps);
        assert!(
            (1..=self.max_completion_steps).contains(&completion_steps),
            "tile_publication: prepared completion exceeded one bounded worker turn",
        );
        let revisions_after = self.source.snapshot().revisions();
        assert_eq!(
            revisions_after.content,
            before.revisions.content.saturating_add(1),
            "tile_publication: one prepared completion must publish one content revision",
        );
        assert_eq!(revisions_after.ordering, before.revisions.ordering);
        assert_eq!(revisions_after.universe, before.revisions.universe);
        assert_eq!(diagnostics.in_flight, 0);
        assert!(diagnostics.current_tiles <= self.source.max_tiles());
        assert!(diagnostics.current_accounted_bytes <= self.source.max_accounted_bytes());
        let table_after = grid_snapshot(&mut self.table.harness).table;
        let reconciled = table_after
            .reconciled_body_cells
            .saturating_sub(before.table.reconciled_body_cells);
        assert!(
            reconciled > 0,
            "tile_publication: prepared completion did not reconcile its intersecting window",
        );
        assert!(
            reconciled <= table_after.retained_window_cell_capacity.max(1),
            "tile_publication: intersecting reconciliation exceeded one retained window",
        );
        assert_eq!(
            table_after.full_window_resets, before.table.full_window_resets,
            "tile_publication: intersecting completion triggered a full-window reset",
        );
        assert!(
            table_after
                .full_layouts
                .saturating_sub(before.table.full_layouts)
                <= 1,
            "tile_publication: prepared completion consumed more than one Table layout",
        );
        assert!(
            table_after
                .source_cell_reads
                .saturating_sub(before.table.source_cell_reads)
                <= table_after.retained_window_cell_capacity.max(1),
            "tile_publication: completion source reads exceeded one retained window",
        );
        self.validated_publications = self.validated_publications.saturating_add(1);
        self.intersecting_reconciles = self.intersecting_reconciles.saturating_add(reconciled);
    }

    fn reset_publication_observations(&mut self) {
        assert!(self.publication_before.is_none());
        assert!(!self.prepared);
        self.validated_publications = 0;
        self.intersecting_reconciles = 0;
    }
}

fn find_grid(element: &dyn AnyElement) -> Option<&VirtualGridElement> {
    if let Some(grid) = element.as_any().downcast_ref::<VirtualGridElement>() {
        return Some(grid);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_grid(child.as_ref()))
}

fn find_table(element: &dyn AnyElement) -> Option<&TableElement> {
    if let Some(table) = element.as_any().downcast_ref::<TableElement>() {
        return Some(table);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_table(child.as_ref()))
}

fn find_table_mut(element: &mut dyn AnyElement) -> Option<&mut TableElement> {
    if element.as_any().is::<TableElement>() {
        return element.as_any_mut().downcast_mut::<TableElement>();
    }
    element
        .children_mut()
        .iter_mut()
        .find_map(|child| find_table_mut(child.as_mut()))
}

fn with_table_mut<R>(harness: &mut Harness, mutate: impl FnOnce(&mut TableElement) -> R) -> R {
    let root = harness
        .container_mut()
        .reconciler_mut()
        .root_mut()
        .expect("benchmark tree has a root");
    mutate(find_table_mut(root).expect("benchmark tree contains a mutable Table"))
}

fn exact_table_position(row: u64, column: u64) -> GridPosition {
    GridPosition {
        rows: AxisPosition::new(TableIndex::new(row), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(column), 0.0).unwrap(),
    }
}

fn set_table_position(harness: &mut Harness, position: GridPosition) {
    let (id, result) = with_table_mut(harness, |table| {
        (Element::element_id(table), table.set_position(position))
    });
    result.unwrap();
    harness
        .container_mut()
        .dirty_registry()
        .record_layout_changed(id);
    harness
        .container_mut()
        .dirty_registry()
        .mark_dirty_with_kind(id, DirtyKind::Paint);
}

fn publish_row_measurements(harness: &mut Harness, measurements: &[(u64, f64)]) {
    let measurements = measurements
        .iter()
        .map(|(row, extent)| AxisMeasurement {
            index: TableIndex::new(*row),
            extent: *extent,
        })
        .collect::<Vec<_>>();
    let (id, result) = with_table_mut(harness, |table| {
        (
            Element::element_id(table),
            table.apply_row_measurements_for_test(&measurements),
        )
    });
    result.unwrap();
    harness
        .container_mut()
        .dirty_registry()
        .record_layout_changed(id);
    harness
        .container_mut()
        .dirty_registry()
        .mark_dirty_with_kind(id, DirtyKind::Paint);
}

fn grid_snapshot(harness: &mut Harness) -> GridSnapshot {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("benchmark tree has a root");
    let grid = find_grid(root).expect("Table owns a scrolling VirtualGrid");
    let table = find_table(root).expect("benchmark tree contains a Table");
    let realized = grid.realized_count();
    GridSnapshot {
        table: table.diagnostics_snapshot(),
        auxiliary_children: AnyElement::children(grid)[realized..]
            .iter()
            .map(|child| child.element_id())
            .collect(),
    }
}

fn table_grid_position(harness: &mut Harness) -> GridPosition {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("benchmark tree has a root");
    find_grid(root)
        .expect("Table owns a scrolling VirtualGrid")
        .viewport_state()
        .position
}

fn table_published_demand_epoch(harness: &mut Harness) -> u64 {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("benchmark tree has a root");
    find_table(root)
        .expect("benchmark tree contains a Table")
        .published_demand_epoch()
}

fn table_published_demand_pin(harness: &mut Harness) -> TableDemandPin {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("benchmark tree has a root");
    find_table(root)
        .expect("benchmark tree contains a Table")
        .pin_published_demand_for_bench()
        .expect("the benchmark Table holds a demand lease")
}

fn table_position(harness: &mut Harness) -> GridPosition {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("benchmark tree has a root");
    find_table(root)
        .expect("benchmark tree contains a Table")
        .position()
}

fn assert_window_bounded(snapshot: TableDiagnosticsSnapshot, workload: &str) {
    assert!(
        snapshot.realized_body_cells <= snapshot.retained_window_cell_capacity,
        "{workload}: body realization escaped retained capacity",
    );
    let row_metric_bound = snapshot.realized_rows.saturating_mul(4).saturating_add(64);
    let column_metric_bound = snapshot
        .realized_header_cells
        .saturating_mul(4)
        .saturating_add(64);
    assert!(
        snapshot.row_axis_range_sum_lookups <= row_metric_bound,
        "{workload}: row metric lookups {} exceed viewport/radix bound {row_metric_bound}",
        snapshot.row_axis_range_sum_lookups,
    );
    assert!(
        snapshot.column_axis_range_sum_lookups <= column_metric_bound,
        "{workload}: column metric lookups {} exceed viewport/radix bound {column_metric_bound}",
        snapshot.column_axis_range_sum_lookups,
    );
}

fn assert_hot_delta(
    bench: &mut TableBenchHarness,
    before: TableDiagnosticsSnapshot,
    frames: u64,
    structural_before: u64,
    spatial_before: u64,
    workload: &str,
) {
    bench.assert_root_retained(workload);
    assert_eq!(
        bench.harness.structural_version(),
        structural_before,
        "{workload}"
    );
    assert_eq!(
        bench.harness.spatial_index_bulk_rebuilds(),
        spatial_before,
        "{workload}: spatial index was rebuilt",
    );
    let after = grid_snapshot(&mut bench.harness).table;
    assert_window_bounded(after, workload);
    assert_eq!(
        after.full_window_resets, before.full_window_resets,
        "{workload}"
    );
    assert!(
        after.full_layouts.saturating_sub(before.full_layouts) <= frames,
        "{workload}: more than one layout per frame",
    );
    let mounts = after.body_mounts.saturating_sub(before.body_mounts);
    let unmounts = after.body_unmounts.saturating_sub(before.body_unmounts);
    assert!(
        mounts.abs_diff(unmounts) <= after.retained_window_cell_capacity.max(1),
        "{workload}: recycler turnover imbalance exceeded one retained window",
    );
    assert!(
        mounts <= frames.saturating_mul(after.retained_window_cell_capacity.max(1)),
        "{workload}: mounts exceeded one retained window per frame",
    );
    assert!(
        unmounts <= frames.saturating_mul(after.retained_window_cell_capacity.max(1)),
        "{workload}: unmounts exceeded one retained window per frame",
    );
    assert_eq!(
        after
            .reconciled_body_cells
            .saturating_sub(before.reconciled_body_cells),
        0,
        "{workload}: scroll reconciled unchanged retained cells",
    );
    assert!(
        after
            .column_layout_snapshot_reads
            .saturating_sub(before.column_layout_snapshot_reads)
            <= frames,
        "{workload}: column layout snapshots exceeded driven frames",
    );
    assert!(
        after
            .source_row_reads
            .saturating_sub(before.source_row_reads)
            <= frames.saturating_mul(after.retained_window_cell_capacity.max(1)),
        "{workload}: row reads exceeded retained windows",
    );
    let descriptor_reads = after
        .source_descriptor_reads
        .saturating_sub(before.source_descriptor_reads);
    let descriptor_bound = frames.saturating_mul(
        after
            .realized_header_cells
            .saturating_add(COLUMN_PROJECTION_OVERSCAN_CELLS),
    );
    assert!(
        descriptor_reads <= descriptor_bound,
        "{workload}: descriptor reads {descriptor_reads} exceeded touched header bound {descriptor_bound}",
    );
    assert!(
        after
            .source_cell_reads
            .saturating_sub(before.source_cell_reads)
            <= frames.saturating_mul(after.retained_window_cell_capacity.max(1)),
        "{workload}: source reads exceeded retained windows",
    );
}

fn vertical_scrollbar_track(harness: &mut Harness) -> (ElementId, Rect) {
    grid_snapshot(harness)
        .auxiliary_children
        .into_iter()
        .filter_map(|id| harness.bounds_of(id).map(|bounds| (id, bounds)))
        .find(|(_, bounds)| bounds.height() > bounds.width() * 2.0)
        .expect("overflowing Table has a vertical scrollbar track")
}

fn press_thumb(harness: &mut Harness, scrollbar: ElementId, track: Rect, y: f32) {
    let _ = harness.dispatch_settle_once(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        modifiers: Modifiers::default(),
        x: track.right() - 2.0,
        y,
        timestamp: EventTimestamp::now(),
    });
    assert_scrollbar_drag_session(harness, scrollbar);
}

fn assert_scrollbar_drag_session(harness: &mut Harness, scrollbar: ElementId) {
    let session = harness
        .container_mut()
        .interaction_state()
        .current_session()
        .expect("thumb press must establish a pointer session");
    assert_eq!(
        session.holder, scrollbar,
        "session holder must be scrollbar"
    );
    assert_eq!(session.routing, SessionRouting::Exclusive);
}

#[allow(clippy::too_many_lines)]
fn bench_table_scroll(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("frame_steady_state/table");

    for (name, x, y) in [
        ("vertical_scroll", 0.0, -ROW_HEIGHT),
        ("horizontal_scroll", -COLUMN_WIDTH, 0.0),
        ("diagonal", -COLUMN_WIDTH, -ROW_HEIGHT),
    ] {
        group.bench_function(name, |bencher| {
            let mut bench = harness(ROWS, COLUMNS, None);
            set_table_position(
                &mut bench.harness,
                GridPosition {
                    rows: kui::composites::AxisPosition::new(TableIndex::new(10_000), 0.0).unwrap(),
                    columns: kui::composites::AxisPosition::new(TableIndex::new(10_000), 0.0)
                        .unwrap(),
                },
            );
            bench.harness.pump();
            for _ in 0..64 {
                bench.harness.scroll_settle_once(
                    -COLUMN_WIDTH,
                    -ROW_HEIGHT,
                    VIEWPORT.width * 0.5,
                    VIEWPORT.height * 0.5,
                );
            }
            let before = grid_snapshot(&mut bench.harness).table;
            assert_window_bounded(before, name);
            bench.assert_root_retained(name);
            let structural = bench.harness.structural_version();
            let spatial = bench.harness.spatial_index_bulk_rebuilds();
            let mut direction = 1.0;
            let mut position_before_dispatch = GridPosition::START;
            let mut driven_frames = 0_u64;
            let id = format!("frame_steady_state/table/{name}");
            // Setup and recycler warm-up are complete. The measured phase is
            // only production input dispatch plus its attributed Table pump.
            iter_custom_with_fixed_alloc_sample(bencher, &id, ALLOCATION_SAMPLE_ITERS, |phase| {
                match phase {
                    BenchIterationPhase::Prepare => {
                        position_before_dispatch = table_grid_position(&mut bench.harness);
                    }
                    BenchIterationPhase::Measure => {
                        bench.harness.scroll_settle_once(
                            direction * x,
                            direction * y,
                            VIEWPORT.width * 0.5,
                            VIEWPORT.height * 0.5,
                        );
                    }
                    BenchIterationPhase::After => {
                        let position_after_dispatch = table_grid_position(&mut bench.harness);
                        if x == 0.0 {
                            assert_eq!(
                                position_after_dispatch.columns, position_before_dispatch.columns,
                                "{name}: vertical-only dispatch changed the column anchor",
                            );
                        } else {
                            assert_ne!(
                                position_after_dispatch.columns, position_before_dispatch.columns,
                                "{name}: horizontal dispatch was a no-op",
                            );
                        }
                        if y == 0.0 {
                            assert_eq!(
                                position_after_dispatch.rows, position_before_dispatch.rows,
                                "{name}: horizontal-only dispatch changed the row anchor",
                            );
                        } else {
                            assert_ne!(
                                position_after_dispatch.rows, position_before_dispatch.rows,
                                "{name}: vertical dispatch was a no-op",
                            );
                        }
                        direction = -direction;
                        driven_frames = driven_frames.saturating_add(1);
                    }
                }
            });
            assert_hot_delta(&mut bench, before, driven_frames, structural, spatial, name);
        });
    }

    group.bench_function("active_scrollbar_drag", |bencher| {
        ElementId::advance_unique_ids_to(ACTIVE_SCROLLBAR_DRAG_FIRST_ID);
        let mut bench = harness(ROWS, COLUMNS, None);
        set_table_position(
            &mut bench.harness,
            GridPosition {
                rows: kui::composites::AxisPosition::new(TableIndex::new(250_000_000), 0.0)
                    .unwrap(),
                columns: kui::composites::AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
            },
        );
        bench.harness.pump();
        for _ in 0..64 {
            bench.harness.scroll_settle_once(
                -COLUMN_WIDTH,
                -ROW_HEIGHT,
                VIEWPORT.width * 0.5,
                VIEWPORT.height * 0.5,
            );
        }
        let (scrollbar, track) = vertical_scrollbar_track(&mut bench.harness);
        // The benchmark is anchored at one quarter of the billion-row extent.
        // Its visible fraction is far below the default 24px minimum thumb,
        // so this is the center of the production default thumb.
        let center_y = track.top()
            + (track.height() - DEFAULT_SCROLLBAR_THUMB_EXTENT) * 0.25
            + DEFAULT_SCROLLBAR_THUMB_EXTENT * 0.5;
        press_thumb(&mut bench.harness, scrollbar, track, center_y);
        let position_before_warm_move = table_grid_position(&mut bench.harness);
        let _ = bench.harness.dispatch_settle_once(InputEvent::MouseMoved {
            x: track.right() - 2.0,
            y: center_y + 1.0,
            timestamp: EventTimestamp::now(),
        });
        let mut position_before_move = table_grid_position(&mut bench.harness);
        assert_ne!(position_before_move, position_before_warm_move);
        assert_scrollbar_drag_session(&mut bench.harness, scrollbar);
        let before = grid_snapshot(&mut bench.harness).table;
        assert_window_bounded(before, "active_scrollbar_drag");
        bench.assert_root_retained("active_scrollbar_drag");
        let structural = bench.harness.structural_version();
        let spatial = bench.harness.spatial_index_bulk_rebuilds();
        let mut direction = -1.0_f32;
        let mut driven_frames = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/active_scrollbar_drag",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    position_before_move = table_grid_position(&mut bench.harness);
                }
                BenchIterationPhase::Measure => {
                    let _ = bench.harness.dispatch_settle_once(InputEvent::MouseMoved {
                        x: track.right() - 2.0,
                        y: center_y + direction,
                        timestamp: EventTimestamp::now(),
                    });
                }
                BenchIterationPhase::After => {
                    let position = table_grid_position(&mut bench.harness);
                    assert_ne!(position, position_before_move);
                    assert_scrollbar_drag_session(&mut bench.harness, scrollbar);
                    direction = -direction;
                    driven_frames = driven_frames.saturating_add(1);
                }
            },
        );
        assert_scrollbar_drag_session(&mut bench.harness, scrollbar);
        assert_hot_delta(
            &mut bench,
            before,
            driven_frames,
            structural,
            spatial,
            "active_scrollbar_drag",
        );
    });

    group.bench_function("deep_jump", |bencher| {
        ElementId::advance_unique_ids_to(DEEP_JUMP_FIRST_ID);
        let mut bench = harness(ROWS, COLUMNS, None);
        for _ in 0..64 {
            bench.harness.scroll_settle_once(
                -COLUMN_WIDTH,
                -ROW_HEIGHT,
                VIEWPORT.width * 0.5,
                VIEWPORT.height * 0.5,
            );
        }
        let before = grid_snapshot(&mut bench.harness).table;
        assert_window_bounded(before, "deep_jump");
        bench.assert_root_retained("deep_jump");
        let mut deep = true;
        let mut expected = exact_table_position(100, 100);
        let mut driven_frames = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/deep_jump",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    let index = if deep { 900_000_000 } else { 100 };
                    expected = exact_table_position(index, index);
                    set_table_position(&mut bench.harness, expected);
                    deep = !deep;
                }
                BenchIterationPhase::Measure => bench.harness.pump(),
                BenchIterationPhase::After => {
                    assert_eq!(
                        table_position(&mut bench.harness),
                        expected,
                        "deep_jump: Table did not reach the prepared anchored target",
                    );
                    driven_frames = driven_frames.saturating_add(1);
                }
            },
        );
        bench.assert_root_retained("deep_jump");
        let after = grid_snapshot(&mut bench.harness).table;
        assert_window_bounded(after, "deep_jump");
        assert!(
            after
                .source_descriptor_reads
                .saturating_sub(before.source_descriptor_reads)
                <= driven_frames
                    .saturating_mul(after.realized_header_cells.saturating_add(2 * 256))
        );
        assert!(
            after
                .source_cell_reads
                .saturating_sub(before.source_cell_reads)
                <= driven_frames.saturating_mul(after.retained_window_cell_capacity.max(1))
        );
    });

    group.bench_function("header_recycle", |bencher| {
        let mut bench = harness(ROWS, COLUMNS, None);
        for _ in 0..64 {
            bench.harness.scroll_settle_once(
                -COLUMN_WIDTH,
                0.0,
                VIEWPORT.width * 0.5,
                VIEWPORT.height * 0.5,
            );
        }
        let before = grid_snapshot(&mut bench.harness).table;
        assert_window_bounded(before, "header_recycle");
        bench.assert_root_retained("header_recycle");
        let structural = bench.harness.structural_version();
        let spatial = bench.harness.spatial_index_bulk_rebuilds();
        let mut direction = 1.0;
        let mut driven_frames = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/header_recycle",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {}
                BenchIterationPhase::Measure => {
                    bench.harness.scroll_settle_once(
                        direction * -(VIEWPORT.width as f64),
                        0.0,
                        VIEWPORT.width * 0.5,
                        VIEWPORT.height * 0.5,
                    );
                }
                BenchIterationPhase::After => {
                    direction = -direction;
                    driven_frames = driven_frames.saturating_add(1);
                }
            },
        );
        assert_hot_delta(
            &mut bench,
            before,
            driven_frames,
            structural,
            spatial,
            "header_recycle",
        );
        let diagnostics = grid_snapshot(&mut bench.harness).table;
        let header_window = diagnostics
            .realized_header_cells
            .saturating_add(COLUMN_PROJECTION_OVERSCAN_CELLS)
            .max(1);
        let header_turnover_bound = driven_frames.saturating_mul(header_window);
        let header_mounts = diagnostics
            .header_mounts
            .saturating_sub(before.header_mounts);
        let header_unmounts = diagnostics
            .header_unmounts
            .saturating_sub(before.header_unmounts);
        let descriptor_reads = diagnostics
            .source_descriptor_reads
            .saturating_sub(before.source_descriptor_reads);
        assert!(header_mounts > 0, "header_recycle: no headers entered");
        assert!(header_unmounts > 0, "header_recycle: no headers left");
        assert!(
            descriptor_reads > 0,
            "header_recycle: no entering descriptors were read",
        );
        assert!(
            header_mounts <= header_turnover_bound,
            "header_recycle: header mounts exceeded entering-column bound",
        );
        assert!(
            header_unmounts <= header_turnover_bound,
            "header_recycle: header unmounts exceeded entering-column bound",
        );
        assert!(
            header_mounts.abs_diff(header_unmounts) <= header_window,
            "header_recycle: header turnover imbalance exceeded one header window",
        );
        assert!(
            descriptor_reads <= header_turnover_bound,
            "header_recycle: descriptor reads exceeded entering-column bound",
        );
        assert_eq!(diagnostics.pinned_headers, 0);
    });

    group.bench_function("tile_publication", |bencher| {
        let mut tiled = TiledBenchHarness::new();
        tiled.prepare();
        tiled.publish();
        tiled.validate_last_publication();
        assert_eq!(tiled.validated_publications, 1);
        assert!(tiled.intersecting_reconciles > 0);
        tiled.reset_publication_observations();
        let before = grid_snapshot(&mut tiled.table.harness).table;
        let source_before = tiled.source.diagnostics();
        let revisions_before = tiled.source.snapshot().revisions();
        assert_eq!(source_before.queued_high_water, 0);
        assert_eq!(source_before.in_flight_high_water, 1);
        assert_window_bounded(before, "tile_publication");
        tiled.table.assert_root_retained("tile_publication");
        let mut driven_publications = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/tile_publication",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => tiled.prepare(),
                BenchIterationPhase::Measure => tiled.publish(),
                BenchIterationPhase::After => {
                    driven_publications = driven_publications.saturating_add(1);
                }
            },
        );
        tiled.validate_last_publication();
        let intersecting_reconciles = tiled.intersecting_reconciles;
        assert_eq!(tiled.validated_publications, driven_publications);
        tiled.table.assert_root_retained("tile_publication");
        let after = grid_snapshot(&mut tiled.table.harness).table;
        assert_window_bounded(after, "tile_publication");
        let source_after = tiled.source.diagnostics();
        let revisions_after = tiled.source.snapshot().revisions();
        assert_eq!(
            source_after
                .request_starts
                .saturating_sub(source_before.request_starts),
            driven_publications,
            "tile_publication: each iteration must start exactly one request batch",
        );
        assert_eq!(
            source_after
                .tiles_requested
                .saturating_sub(source_before.tiles_requested),
            driven_publications,
            "tile_publication: each iteration must request exactly one tile",
        );
        let completion_steps = source_after
            .completion_steps
            .saturating_sub(source_before.completion_steps);
        assert!(
            completion_steps >= driven_publications
                && completion_steps
                    <= driven_publications.saturating_mul(tiled.max_completion_steps),
            "tile_publication: completion work escaped one bounded worker turn per publication",
        );
        let content_revisions = revisions_after
            .content
            .saturating_sub(revisions_before.content);
        assert!(
            content_revisions >= driven_publications
                && content_revisions <= driven_publications.saturating_mul(2),
            "tile_publication: demand planning plus completion exceeded two content revisions per iteration",
        );
        assert_eq!(revisions_after.ordering, revisions_before.ordering);
        assert_eq!(revisions_after.universe, revisions_before.universe);
        assert_eq!(
            source_after
                .deduplicated_requests
                .saturating_sub(source_before.deduplicated_requests),
            0,
            "tile_publication: unique rotating requests must not deduplicate",
        );
        assert_eq!(
            source_after
                .coalesced_requests
                .saturating_sub(source_before.coalesced_requests),
            0,
            "tile_publication: one-tile batches must not coalesce",
        );
        assert_eq!(
            source_after
                .mailbox_coalesces
                .saturating_sub(source_before.mailbox_coalesces),
            0,
            "tile_publication: serialized publication must not coalesce mailbox work",
        );
        assert_eq!(
            source_after
                .canceled_requests
                .saturating_sub(source_before.canceled_requests),
            0,
            "tile_publication: completed visible requests must not cancel",
        );
        assert_eq!(
            source_after.retries.saturating_sub(source_before.retries),
            0,
            "tile_publication: successful completions must not retry",
        );
        assert_eq!(
            source_after
                .queued_high_water
                .saturating_sub(source_before.queued_high_water),
            0,
            "tile_publication: warmed serialized queue high-water must stay fixed",
        );
        assert_eq!(
            source_after
                .in_flight_high_water
                .saturating_sub(source_before.in_flight_high_water),
            0,
            "tile_publication: warmed one-request in-flight high-water must stay fixed",
        );
        assert_eq!(source_after.in_flight, 0);
        assert!(source_after.current_tiles <= tiled.source.max_tiles());
        assert!(source_after.current_accounted_bytes <= tiled.source.max_accounted_bytes());
        assert!(intersecting_reconciles >= driven_publications);
        assert!(
            intersecting_reconciles
                <= driven_publications.saturating_mul(after.retained_window_cell_capacity.max(1)),
        );
    });

    group.bench_function("sparse_selection", |bencher| {
        let selection = Arc::new(TableSelectionController::new());
        let mut bench = harness(ROWS, COLUMNS, Some(Arc::clone(&selection)));
        let revisions = SelectionRevisions::default();
        let columns = AxisRange::from_u64(0, COLUMNS).unwrap();
        selection.set_cell_range(
            revisions,
            CellRange::new(AxisRange::from_u64(0, 3).unwrap(), columns),
        );
        selection.add_cell_range(
            revisions,
            CellRange::new(AxisRange::from_u64(5, 8).unwrap(), columns),
        );
        selection.add_cell_range(
            revisions,
            CellRange::new(AxisRange::from_u64(900_000_000, ROWS).unwrap(), columns),
        );
        selection.select_all(0);
        selection.toggle_key(7);
        selection.toggle_key(11);
        bench.harness.pump();
        let snapshot = selection.snapshot();
        assert_eq!(snapshot.cells.regions.region_count(), 3);
        assert_eq!(snapshot.rows.excluded_key_count(), 2);
        let before = grid_snapshot(&mut bench.harness).table;
        assert_window_bounded(before, "sparse_selection");
        bench.assert_root_retained("sparse_selection");
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/sparse_selection",
            ALLOCATION_SAMPLE_ITERS,
            |phase| {
                if phase == BenchIterationPhase::Measure {
                    bench.harness.pump();
                }
            },
        );
        bench.assert_root_retained("sparse_selection");
        let snapshot = selection.snapshot();
        assert_eq!(snapshot.cells.regions.region_count(), 3);
        assert_eq!(snapshot.rows.excluded_key_count(), 2);
        let diagnostics = grid_snapshot(&mut bench.harness).table;
        assert_window_bounded(diagnostics, "sparse_selection");
        assert!(diagnostics.selection_regions <= 3);
        assert!(diagnostics.selection_paint_quads <= diagnostics.realized_body_cells);
        assert!(
            diagnostics.selection_update_allocations
                <= diagnostics.retained_window_cell_capacity.max(1),
        );
    });

    group.bench_function("selection_drag", |bencher| {
        let selection = Arc::new(TableSelectionController::new());
        let mut bench = harness(ROWS, COLUMNS, Some(Arc::clone(&selection)));
        bench.harness.mouse_down(MouseButton::Left, 120.0, 100.0);
        bench.harness.move_mouse(200.0, 150.0);
        bench.harness.move_mouse(240.0, 170.0);
        assert!(
            bench
                .harness
                .container_mut()
                .interaction_state()
                .has_session()
        );
        let before = grid_snapshot(&mut bench.harness).table;
        assert_window_bounded(before, "selection_drag");
        bench.assert_root_retained("selection_drag");
        let mut direction = 1.0_f32;
        let mut position_before_move = GridPosition::START;
        let mut driven_frames = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/selection_drag",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    bench.harness.advance_time(Duration::from_millis(16));
                    position_before_move = table_grid_position(&mut bench.harness);
                }
                BenchIterationPhase::Measure => {
                    let _ = bench.harness.dispatch_settle_once(InputEvent::MouseMoved {
                        x: 790.0,
                        y: 590.0 - direction,
                        timestamp: EventTimestamp::now(),
                    });
                }
                BenchIterationPhase::After => {
                    let position_after_move = table_grid_position(&mut bench.harness);
                    assert_ne!(
                        position_after_move.rows, position_before_move.rows,
                        "selection_drag: measured bottom-edge move did not autoscroll rows",
                    );
                    assert_ne!(
                        position_after_move.columns, position_before_move.columns,
                        "selection_drag: measured right-edge move did not autoscroll columns",
                    );
                    direction = -direction;
                    driven_frames = driven_frames.saturating_add(1);
                }
            },
        );
        assert!(driven_frames > 0);
        assert_eq!(selection.snapshot().cells.regions.region_count(), 1);
        let diagnostics = grid_snapshot(&mut bench.harness).table;
        assert!(diagnostics.selection_paint_quads <= diagnostics.realized_body_cells);
        assert!(
            diagnostics.selection_update_allocations
                <= diagnostics.retained_window_cell_capacity.max(1),
            "selection_drag: one normalized update exceeded retained-window allocation storage",
        );
        bench
            .harness
            .mouse_up(MouseButton::Left, 790.0, 590.0 - direction);
        assert!(
            !bench
                .harness
                .container_mut()
                .interaction_state()
                .has_session()
        );
        selection.clear();
        bench.harness.pump_until_idle();
        let diagnostics = grid_snapshot(&mut bench.harness).table;
        assert_eq!(diagnostics.pinned_body_cells, 0);
        assert_eq!(diagnostics.pinned_headers, 0);
        bench.assert_root_retained("selection_drag");
    });

    group.bench_function("count_invariance", |bencher| {
        let mut small = harness(100, 100, None);
        let mut medium = harness(1_000_000, 100_000, None);
        let mut huge = harness(ROWS, COLUMNS, None);
        let small_diagnostics = grid_snapshot(&mut small.harness).table;
        let medium_diagnostics = grid_snapshot(&mut medium.harness).table;
        let huge_diagnostics = grid_snapshot(&mut huge.harness).table;
        assert_eq!(
            medium_diagnostics.realized_body_cells,
            small_diagnostics.realized_body_cells
        );
        assert_eq!(
            huge_diagnostics.realized_body_cells,
            small_diagnostics.realized_body_cells
        );
        assert_eq!(
            medium_diagnostics.realized_header_cells,
            small_diagnostics.realized_header_cells
        );
        assert_eq!(
            huge_diagnostics.realized_header_cells,
            small_diagnostics.realized_header_cells
        );
        assert_eq!(
            medium_diagnostics.retained_window_cell_capacity,
            small_diagnostics.retained_window_cell_capacity
        );
        assert_eq!(
            huge_diagnostics.retained_window_cell_capacity,
            small_diagnostics.retained_window_cell_capacity
        );
        assert_window_bounded(small_diagnostics, "count_invariance/small");
        assert_window_bounded(medium_diagnostics, "count_invariance/medium");
        assert_window_bounded(huge_diagnostics, "count_invariance/huge");
        small.assert_root_retained("count_invariance/small");
        medium.assert_root_retained("count_invariance/medium");
        huge.assert_root_retained("count_invariance/huge");
        let mut nonuniform_small = NonuniformBenchHarness::new(100, 100);
        let mut nonuniform_medium = NonuniformBenchHarness::new(1_000_000, 100_000);
        let mut nonuniform_huge = NonuniformBenchHarness::new(ROWS, COLUMNS);
        let nonuniform_before = [
            grid_snapshot(&mut nonuniform_small.table.harness).table,
            grid_snapshot(&mut nonuniform_medium.table.harness).table,
            grid_snapshot(&mut nonuniform_huge.table.harness).table,
        ];
        assert_eq!(
            nonuniform_before[1].realized_body_cells,
            nonuniform_before[0].realized_body_cells
        );
        assert_eq!(
            nonuniform_before[2].realized_body_cells,
            nonuniform_before[0].realized_body_cells
        );
        for diagnostics in nonuniform_before {
            assert_window_bounded(diagnostics, "count_invariance/nonuniform");
        }
        nonuniform_small
            .table
            .assert_root_retained("count_invariance/nonuniform-small");
        nonuniform_medium
            .table
            .assert_root_retained("count_invariance/nonuniform-medium");
        nonuniform_huge
            .table
            .assert_root_retained("count_invariance/nonuniform-huge");
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/count_invariance",
            ALLOCATION_SAMPLE_ITERS,
            |phase| {
                if phase == BenchIterationPhase::Measure {
                    small.harness.pump();
                    medium.harness.pump();
                    huge.harness.pump();
                    nonuniform_small.table.harness.pump();
                    nonuniform_medium.table.harness.pump();
                    nonuniform_huge.table.harness.pump();
                }
            },
        );
        let nonuniform_after = [
            grid_snapshot(&mut nonuniform_small.table.harness).table,
            grid_snapshot(&mut nonuniform_medium.table.harness).table,
            grid_snapshot(&mut nonuniform_huge.table.harness).table,
        ];
        small.assert_root_retained("count_invariance/small");
        medium.assert_root_retained("count_invariance/medium");
        huge.assert_root_retained("count_invariance/huge");
        for (index, diagnostics) in nonuniform_after.iter().copied().enumerate() {
            assert!(diagnostics.sparse_metric_nodes <= 128);
            assert!(
                diagnostics
                    .column_layout_snapshot_reads
                    .saturating_sub(nonuniform_before[index].column_layout_snapshot_reads)
                    <= 2
            );
            assert_window_bounded(diagnostics, "count_invariance/nonuniform");
        }
        assert_eq!(
            nonuniform_after[1].realized_body_cells,
            nonuniform_after[0].realized_body_cells
        );
        assert_eq!(
            nonuniform_after[2].realized_body_cells,
            nonuniform_after[0].realized_body_cells
        );
        nonuniform_small
            .table
            .assert_root_retained("count_invariance/nonuniform-small");
        nonuniform_medium
            .table
            .assert_root_retained("count_invariance/nonuniform-medium");
        nonuniform_huge
            .table
            .assert_root_retained("count_invariance/nonuniform-huge");
    });

    group.bench_function("resize_commit", |bencher| {
        let mut bench = InMemoryOperationHarness::new();
        let before = grid_snapshot(&mut bench.table.harness).table;
        let revisions_before = bench.column_revisions();
        assert_window_bounded(before, "resize_commit");
        bench.table.assert_root_retained("resize_commit");
        let mut width = 100.0;
        let mut token = bench.token();
        let mut driven_frames = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/resize_commit",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    token = bench.token();
                }
                BenchIterationPhase::Measure => {
                    bench.resize(token, width);
                    bench.table.harness.pump();
                }
                BenchIterationPhase::After => {
                    width = if width == 100.0 { 104.0 } else { 100.0 };
                    driven_frames = driven_frames.saturating_add(1);
                }
            },
        );
        let revisions_after = bench.column_revisions();
        assert_eq!(
            revisions_after
                .metrics
                .saturating_sub(revisions_before.metrics),
            driven_frames,
            "resize_commit: every accepted operation must advance metrics exactly once",
        );
        assert_eq!(revisions_after.content, revisions_before.content);
        assert_eq!(revisions_after.order, revisions_before.order);
        assert_eq!(revisions_after.schema, revisions_before.schema);
        let diagnostics = grid_snapshot(&mut bench.table.harness).table;
        assert!(
            diagnostics
                .reconciled_body_cells
                .saturating_sub(before.reconciled_body_cells)
                <= driven_frames.saturating_mul(diagnostics.retained_window_cell_capacity.max(1))
        );
        assert_eq!(diagnostics.pinned_headers, 0);
        assert!(
            !bench
                .table
                .harness
                .container_mut()
                .interaction_state()
                .has_session()
        );
        bench.table.assert_root_retained("resize_commit");
    });

    group.bench_function("reorder_commit", |bencher| {
        let mut bench = InMemoryOperationHarness::new();
        let before = grid_snapshot(&mut bench.table.harness).table;
        let revisions_before = bench.column_revisions();
        assert_window_bounded(before, "reorder_commit");
        bench.table.assert_root_retained("reorder_commit");
        let mut reversed = false;
        let mut token = bench.token();
        let mut before_column = None;
        let mut driven_frames = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            bencher,
            "frame_steady_state/table/reorder_commit",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    token = bench.token();
                    before_column = reversed.then_some(1);
                }
                BenchIterationPhase::Measure => {
                    bench.reorder(token, before_column);
                    bench.table.harness.pump();
                }
                BenchIterationPhase::After => {
                    reversed = !reversed;
                    driven_frames = driven_frames.saturating_add(1);
                }
            },
        );
        let revisions_after = bench.column_revisions();
        assert_eq!(
            revisions_after.order.saturating_sub(revisions_before.order),
            driven_frames,
            "reorder_commit: every accepted operation must advance order exactly once",
        );
        assert_eq!(revisions_after.content, revisions_before.content);
        assert_eq!(revisions_after.schema, revisions_before.schema);
        assert_eq!(revisions_after.metrics, revisions_before.metrics);
        let diagnostics = grid_snapshot(&mut bench.table.harness).table;
        assert!(
            diagnostics
                .reconciled_body_cells
                .saturating_sub(before.reconciled_body_cells)
                <= driven_frames.saturating_mul(diagnostics.retained_window_cell_capacity.max(1))
        );
        assert_eq!(diagnostics.pinned_headers, 0);
        assert!(
            !bench
                .table
                .harness
                .container_mut()
                .interaction_state()
                .has_session()
        );
        bench.table.assert_root_retained("reorder_commit");
    });

    // Each row: Prepare picks the keys and payloads; Measure admits one
    // upsert, runs its job on this thread and pumps one frame. Value-only
    // upserts under a sort on the key: no row moves, so ordering never
    // advances and content advances once a frame. The flag marks a row whose
    // visible keys reach the grid as ranges: it never resets the window and
    // reconciles at most those rows' cells.
    let upsert_rows: [(&str, UpsertKeys, bool); 3] = [
        // One visible row, cycling through the first sixteen.
        ("upsert_1_of_100k", |frame: u64| vec![frame % 16], true),
        // Twenty rows 5,000 apart: twenty ranges, past the table inbox's
        // detail cap, so the window resets.
        (
            "upsert_20_of_100k",
            |frame: u64| (0..20).map(|step| step * 5_000 + frame % 16).collect(),
            false,
        ),
        // Eight adjacent visible rows: one range.
        ("range_update", |_: u64| (2..10).collect(), true),
    ];
    for (name, keys, reaches_grid_as_ranges) in upsert_rows {
        group.bench_function(name, |bencher| {
            let mut bench = InMemoryUpsertHarness::new();
            bench.table.assert_root_retained(name);
            let before = bench.revisions();
            let diagnostics_before = grid_snapshot(&mut bench.table.harness).table;
            let mut rows = Vec::new();
            let mut frame = 0_u64;
            iter_custom_with_fixed_alloc_sample(
                bencher,
                &format!("frame_steady_state/table/{name}"),
                ALLOCATION_SAMPLE_ITERS,
                |phase| match phase {
                    BenchIterationPhase::Prepare => {
                        rows = bench.next_rows(keys(frame));
                    }
                    BenchIterationPhase::Measure => {
                        bench.upsert_and_pump(std::mem::take(&mut rows));
                    }
                    BenchIterationPhase::After => {
                        frame = frame.saturating_add(1);
                    }
                },
            );
            let after = bench.revisions();
            assert_eq!(
                after.content.saturating_sub(before.content),
                frame,
                "{name}: every upsert must advance content exactly once",
            );
            assert_eq!(after.ordering, before.ordering, "{name}: no row moves");
            if reaches_grid_as_ranges {
                let diagnostics = grid_snapshot(&mut bench.table.harness).table;
                assert_eq!(
                    diagnostics.full_window_resets, diagnostics_before.full_window_resets,
                    "{name}: a value-only upsert must not reset the window",
                );
                let reconciled =
                    diagnostics.reconciled_body_cells - diagnostics_before.reconciled_body_cells;
                let bound = frame * u64::try_from(keys(0).len()).unwrap() * UPSERT_COLUMNS;
                assert!(
                    reconciled <= bound,
                    "{name}: each upsert reconciles at most its rows' cells: {reconciled} > {bound}",
                );
            }
            bench.table.assert_root_retained(name);
        });
    }

    group.finish();
}

criterion_group!(benches, bench_table_scroll);
criterion_main!(benches);
