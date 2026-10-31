#![cfg(feature = "test-introspection")]

#[global_allocator]
static TEST_ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use kui::component::primitives::Empty;
use kui::component::{AnyElement, AnyView};
use kui::composites::{AxisRange, CellRange, ScrollPhysics, ScrollbarVisibility, TableIndex};
use kui::input::{Key, Modifiers, MouseButton, NamedKey};
use kui::layout::Rect;
use kui::lifecycle::RuntimeContext;
use kui::state::Observable;
use kui::{DynView, Reactive, ReactiveContext};
use kui_table::{
    ChangedColumns, ColumnCapabilities, ColumnWidth, DataChangeKind, DataRevisions,
    DemandDirection, DemandPriority, IntentCompletion, IntentReceipt, IntentState, IntentToken,
    JitterSource, LoadedTile, SyntheticTableColumnSource, Table, TableChangeSet, TableClock,
    TableColumnDescriptor, TableColumnSource, TableDataError, TableDataSource, TableDelayFuture,
    TableDemandLease, TableDemandWindow, TableElement, TableLoadState, TableRetryRequest,
    TableSelectionController, TableTileLoader, TableViewportDemand, TileCoordinate, TileLoadFuture,
    TileRequest, TileRequestBatch, TileShape, TiledSourceConfig, TiledTableDataSource,
    tile_memory_accounting_for_test,
};
use kui_test::Harness;
use smallvec::smallvec;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

struct NeverLoader;

impl TableTileLoader<String, u64, u64> for NeverLoader {
    fn load(
        &self,
        _request: TileRequestBatch<u64>,
        _cancellation: CancellationToken,
    ) -> TileLoadFuture<String, u64, u64> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct ImmediateClock;

fn test_clock_now() -> Instant {
    *static_test_clock_now()
}

fn static_test_clock_now() -> &'static Instant {
    static NOW: OnceLock<Instant> = OnceLock::new();
    NOW.get_or_init(Instant::now)
}

impl TableClock for ImmediateClock {
    fn now(&self) -> Instant {
        test_clock_now()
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

struct OneJitter;

impl JitterSource for OneJitter {
    fn sample_unit(&self) -> f64 {
        1.0
    }
}

struct DelayRequest {
    duration: Duration,
    release: oneshot::Sender<()>,
}

struct ManualClock {
    delays: mpsc::Sender<DelayRequest>,
}

impl TableClock for ManualClock {
    fn now(&self) -> Instant {
        test_clock_now()
    }

    fn delay_until(&self, deadline: Instant) -> TableDelayFuture {
        let duration = deadline.saturating_duration_since(self.now());
        let (release, wait) = oneshot::channel();
        self.delays
            .try_send(DelayRequest { duration, release })
            .expect("manual clock delay queue is bounded and drained by the test");
        Box::pin(async move {
            let _ = wait.await;
        })
    }
}

struct CountingClock {
    origin: Instant,
    now_calls: Arc<AtomicUsize>,
    delays: mpsc::Sender<DelayRequest>,
}

impl TableClock for CountingClock {
    fn now(&self) -> Instant {
        let call = self.now_calls.fetch_add(1, Ordering::Relaxed);
        self.origin + Duration::from_secs(call as u64)
    }

    fn delay_until(&self, deadline: Instant) -> TableDelayFuture {
        let duration = deadline.saturating_duration_since(self.origin);
        let (release, wait) = oneshot::channel();
        self.delays
            .try_send(DelayRequest { duration, release })
            .expect("counting clock delay queue is bounded and drained by the test");
        Box::pin(async move {
            let _ = wait.await;
        })
    }
}

struct CountingJitter {
    calls: Arc<AtomicUsize>,
}

impl JitterSource for CountingJitter {
    fn sample_unit(&self) -> f64 {
        self.calls.fetch_add(1, Ordering::Relaxed);
        1.0
    }
}

struct FrozenClock {
    now: Arc<Mutex<Instant>>,
    delays: mpsc::Sender<DelayRequest>,
}

impl TableClock for FrozenClock {
    fn now(&self) -> Instant {
        *self.now.lock().expect("frozen clock mutex is not poisoned")
    }

    fn delay_until(&self, deadline: Instant) -> TableDelayFuture {
        let duration = deadline.saturating_duration_since(self.now());
        if duration.is_zero() {
            return Box::pin(async {});
        }
        let (release, wait) = oneshot::channel();
        self.delays
            .try_send(DelayRequest { duration, release })
            .expect("frozen clock delay queue is bounded and drained by the test");
        Box::pin(async move {
            let _ = wait.await;
        })
    }
}

struct CancelAwareDelayRequest {
    duration: Duration,
    release: oneshot::Sender<()>,
    dropped: oneshot::Receiver<()>,
}

struct CancelAwareClock {
    delays: mpsc::Sender<CancelAwareDelayRequest>,
}

struct DelayDropNotice(Option<oneshot::Sender<()>>);

impl Drop for DelayDropNotice {
    fn drop(&mut self) {
        if let Some(dropped) = self.0.take() {
            let _ = dropped.send(());
        }
    }
}

impl TableClock for CancelAwareClock {
    fn now(&self) -> Instant {
        test_clock_now()
    }

    fn delay_until(&self, deadline: Instant) -> TableDelayFuture {
        let duration = deadline.saturating_duration_since(self.now());
        let (release, wait) = oneshot::channel();
        let (dropped, observe_drop) = oneshot::channel();
        self.delays
            .try_send(CancelAwareDelayRequest {
                duration,
                release,
                dropped: observe_drop,
            })
            .expect("cancel-aware delay queue is bounded and drained by the test");
        Box::pin(async move {
            let _drop_notice = DelayDropNotice(Some(dropped));
            let _ = wait.await;
        })
    }
}

struct RecordingLoader {
    requests: mpsc::Sender<TileRequestBatch<u64>>,
}

type TestLoadResult = Result<Vec<LoadedTile<String, u64, u64>>, TableDataError>;

struct PendingBatch {
    batch: TileRequestBatch<u64>,
    cancellation: CancellationToken,
    respond: oneshot::Sender<TestLoadResult>,
}

struct ControlledLoader {
    starts: mpsc::Sender<PendingBatch>,
}

type StringKeyLoadResult = Result<Vec<LoadedTile<String, u64, String>>, TableDataError>;

struct StringKeyPendingBatch {
    batch: TileRequestBatch<String>,
    respond: oneshot::Sender<StringKeyLoadResult>,
}

struct StringKeyControlledLoader {
    starts: mpsc::Sender<StringKeyPendingBatch>,
}

impl TableTileLoader<String, u64, String> for StringKeyControlledLoader {
    fn load(
        &self,
        batch: TileRequestBatch<String>,
        cancellation: CancellationToken,
    ) -> TileLoadFuture<String, u64, String> {
        let starts = self.starts.clone();
        Box::pin(async move {
            let (respond, response) = oneshot::channel();
            starts
                .send(StringKeyPendingBatch { batch, respond })
                .await
                .map_err(|_| TableDataError::invalid("string-key test start receiver dropped"))?;
            tokio::select! {
                () = cancellation.cancelled() => Err(TableDataError::new(
                    kui_table::TableErrorKind::Permanent,
                    "string-key test request cancelled",
                )),
                result = response => result.map_err(|_| {
                    TableDataError::invalid("string-key test responder dropped")
                })?,
            }
        })
    }
}

impl TableTileLoader<String, u64, u64> for ControlledLoader {
    fn load(
        &self,
        batch: TileRequestBatch<u64>,
        cancellation: CancellationToken,
    ) -> TileLoadFuture<String, u64, u64> {
        let starts = self.starts.clone();
        Box::pin(async move {
            let (respond, response) = oneshot::channel();
            starts
                .send(PendingBatch {
                    batch,
                    cancellation: cancellation.clone(),
                    respond,
                })
                .await
                .map_err(|_| TableDataError::invalid("test start receiver dropped"))?;
            tokio::select! {
                () = cancellation.cancelled() => Err(TableDataError::new(
                    kui_table::TableErrorKind::Permanent,
                    "test request cancelled",
                )),
                result = response => result.map_err(|_| TableDataError::invalid("test responder dropped"))?,
            }
        })
    }
}

fn ready_tile(
    request: &TileRequest<u64>,
    label: &str,
    declared_payload_bytes: usize,
) -> LoadedTile<String, u64, u64> {
    let row_keys = (request.rows.start().get()..request.rows.end_exclusive().get())
        .map(|row| TableLoadState::Ready(row + 1_000))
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
            cells.push(TableLoadState::Ready(format!("{label}:{row}:{column}")));
        }
    }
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

impl TableTileLoader<String, u64, u64> for RecordingLoader {
    fn load(
        &self,
        request: TileRequestBatch<u64>,
        cancellation: CancellationToken,
    ) -> TileLoadFuture<String, u64, u64> {
        let requests = self.requests.clone();
        Box::pin(async move {
            requests
                .send(request)
                .await
                .map_err(|_| TableDataError::invalid("test request receiver dropped"))?;
            cancellation.cancelled().await;
            Err(TableDataError::retryable("test request cancelled"))
        })
    }
}

fn exact_demand(
    rows: core::ops::Range<u64>,
    columns: core::ops::Range<u64>,
    epoch: u64,
    data_generation: u64,
) -> TableViewportDemand<u64> {
    let region = CellRange::new(
        AxisRange::from_u64(rows.start, rows.end).unwrap(),
        AxisRange::from_u64(columns.start, columns.end).unwrap(),
    );
    let visible = TableDemandWindow::new(DemandPriority::Visible, smallvec![region]).unwrap();
    let overscan = TableDemandWindow::new(DemandPriority::Overscan, smallvec![region]).unwrap();
    let predicted = TableDemandWindow::new(DemandPriority::Predicted, smallvec![region]).unwrap();
    let column_keys = columns
        .clone()
        .map(|column| (TableIndex::new(column), column + 10))
        .collect::<Vec<_>>()
        .into();
    TableViewportDemand::new(
        epoch,
        data_generation,
        visible,
        overscan,
        predicted,
        column_keys,
    )
    .unwrap()
}

fn projected_demand(
    rows: core::ops::Range<u64>,
    columns: core::ops::Range<u64>,
    epoch: u64,
    data_generation: u64,
    column_keys: Arc<[(TableIndex, u64)]>,
) -> TableViewportDemand<u64> {
    let region = CellRange::new(
        AxisRange::from_u64(rows.start, rows.end).unwrap(),
        AxisRange::from_u64(columns.start, columns.end).unwrap(),
    );
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![region]).unwrap(),
        column_keys,
    )
    .unwrap()
}

fn tiered_row_demand(epoch: u64, data_generation: u64) -> TableViewportDemand<u64> {
    let columns = AxisRange::from_u64(0, 1).unwrap();
    let region = |rows| CellRange::new(AxisRange::from_u64(0, rows).unwrap(), columns);
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![region(2)]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![region(4)]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![region(6)]).unwrap(),
        Arc::from([(TableIndex::ZERO, 10)]),
    )
    .unwrap()
}

fn single_priority_demand(
    priority: DemandPriority,
    rows: core::ops::Range<u64>,
    epoch: u64,
    data_generation: u64,
) -> TableViewportDemand<u64> {
    let region = CellRange::new(
        AxisRange::from_u64(rows.start, rows.end).unwrap(),
        AxisRange::from_u64(0, 1).unwrap(),
    );
    let visible = if priority == DemandPriority::Visible {
        smallvec![region]
    } else {
        smallvec![]
    };
    let overscan = if priority != DemandPriority::Predicted {
        smallvec![region]
    } else {
        smallvec![]
    };
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, visible).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, overscan).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![region]).unwrap(),
        Arc::from([(TableIndex::ZERO, 10)]),
    )
    .unwrap()
}

fn exact_demand_with_key(
    rows: core::ops::Range<u64>,
    display_column: u64,
    column_key: u64,
    epoch: u64,
    data_generation: u64,
) -> TableViewportDemand<u64> {
    let region = CellRange::new(
        AxisRange::from_u64(rows.start, rows.end).unwrap(),
        AxisRange::from_u64(display_column, display_column + 1).unwrap(),
    );
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![region]).unwrap(),
        Arc::from([(TableIndex::new(display_column), column_key)]),
    )
    .unwrap()
}

fn empty_demand(epoch: u64, data_generation: u64) -> TableViewportDemand<u64> {
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![]).unwrap(),
        Arc::from([]),
    )
    .unwrap()
}

fn predicted_row_demand(
    visible_rows: core::ops::Range<u64>,
    predicted_rows: core::ops::Range<u64>,
    epoch: u64,
    data_generation: u64,
) -> TableViewportDemand<u64> {
    let columns = AxisRange::from_u64(0, 1).unwrap();
    let visible = CellRange::new(
        AxisRange::from_u64(visible_rows.start, visible_rows.end).unwrap(),
        columns,
    );
    let predicted = CellRange::new(
        AxisRange::from_u64(predicted_rows.start, predicted_rows.end).unwrap(),
        columns,
    );
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![visible]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![visible]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![predicted]).unwrap(),
        Arc::from([(TableIndex::ZERO, 10)]),
    )
    .unwrap()
}

fn diagonal_demand(epoch: u64, data_generation: u64) -> TableViewportDemand<u64> {
    let first = CellRange::new(
        AxisRange::from_u64(0, 4).unwrap(),
        AxisRange::from_u64(0, 4).unwrap(),
    );
    let second = CellRange::new(
        AxisRange::from_u64(4, 8).unwrap(),
        AxisRange::from_u64(4, 8).unwrap(),
    );
    let regions = smallvec![first, second];
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, regions.clone()).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, regions.clone()).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, regions).unwrap(),
        (0..8)
            .map(|column| (TableIndex::new(column), column + 10))
            .collect::<Vec<_>>()
            .into(),
    )
    .unwrap()
}

fn three_region_row_demand(
    first_row: u64,
    epoch: u64,
    data_generation: u64,
) -> TableViewportDemand<u64> {
    let columns = AxisRange::from_u64(0, 1).unwrap();
    let regions = smallvec![
        CellRange::new(
            AxisRange::from_u64(first_row, first_row + 1).unwrap(),
            columns,
        ),
        CellRange::new(
            AxisRange::from_u64(first_row + 2, first_row + 3).unwrap(),
            columns,
        ),
        CellRange::new(
            AxisRange::from_u64(first_row + 4, first_row + 5).unwrap(),
            columns,
        ),
    ];
    TableViewportDemand::new(
        epoch,
        data_generation,
        TableDemandWindow::new(DemandPriority::Visible, regions.clone()).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, regions.clone()).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, regions).unwrap(),
        Arc::from([(TableIndex::ZERO, 10)]),
    )
    .unwrap()
}

fn test_config(rows: u32, columns: u32) -> TiledSourceConfig {
    TiledSourceConfig {
        shape: TileShape::new(rows, columns).unwrap(),
        ..TiledSourceConfig::default()
    }
}

fn accounted_tile_bytes(rows: u32, columns: u32, declared_payload_bytes: usize) -> usize {
    tile_memory_accounting_for_test(rows as usize, columns as usize, declared_payload_bytes)
        .unwrap()
        .2
}

fn accounted_tile_budget(rows: u32, columns: u32, payloads: &[usize]) -> usize {
    payloads
        .iter()
        .map(|payload| accounted_tile_bytes(rows, columns, *payload))
        .sum()
}

type IntegrationTiledSource = TiledTableDataSource<String, u64, u64>;

#[derive(Clone, Default)]
struct IntegrationSourceSlot(Option<Arc<IntegrationTiledSource>>);

impl PartialEq for IntegrationSourceSlot {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }
}

fn integration_columns() -> Arc<dyn TableColumnSource<String, u64>> {
    let width = ColumnWidth::fixed(80.0).unwrap();
    Arc::new(
        SyntheticTableColumnSource::new(TableIndex::new(1), width, move |_index| {
            TableColumnDescriptor::text(10, "Column 10", width, ColumnCapabilities::default())
        })
        .unwrap(),
    )
}

fn integration_harness(slot: Observable<IntegrationSourceSlot>) -> Harness {
    let columns = integration_columns();
    Harness::builder()
        .legacy_pump()
        .size(400.0, 240.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let Some(source) = ctx.read(&slot).0 else {
                        return DynView::new(Box::new(Empty) as Box<dyn AnyView>);
                    };
                    let data: Arc<dyn TableDataSource<String, u64, u64>> = source;
                    Box::new(
                        Table::new(data, Arc::clone(&columns))
                            .physics(ScrollPhysics::disabled())
                            .scrollbar_visibility(ScrollbarVisibility::Hidden),
                    )
                })
            }))
        })
}

fn large_integration_harness(
    slot: Observable<IntegrationSourceSlot>,
    column_count: TableIndex,
    selection: Arc<TableSelectionController<u64>>,
) -> Harness {
    let width = ColumnWidth::fixed(80.0).unwrap();
    let columns: Arc<dyn TableColumnSource<String, u64>> = Arc::new(
        SyntheticTableColumnSource::new(column_count, width, move |index| {
            TableColumnDescriptor::text(
                index.get() + 10,
                format!("Column {}", index.get()),
                width,
                ColumnCapabilities::default(),
            )
        })
        .unwrap(),
    );
    Harness::builder()
        .legacy_pump()
        .size(480.0, 300.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let Some(source) = ctx.read(&slot).0 else {
                        return DynView::new(Box::new(Empty) as Box<dyn AnyView>);
                    };
                    let data: Arc<dyn TableDataSource<String, u64, u64>> = source;
                    Box::new(
                        Table::new(data, Arc::clone(&columns))
                            .selection_controller(Arc::clone(&selection))
                            .physics(ScrollPhysics::disabled())
                            .scrollbar_visibility(ScrollbarVisibility::Hidden),
                    )
                })
            }))
        })
}

fn attach_large_integration_source(
    harness: &mut Harness,
    slot: &Observable<IntegrationSourceSlot>,
    loader: Arc<dyn TableTileLoader<String, u64, u64>>,
    rows: TableIndex,
    config: TiledSourceConfig,
) -> Arc<IntegrationTiledSource> {
    let runtime = harness.container_mut().runtime_context().clone();
    let source = {
        let _runtime_guard = runtime.enter();
        Arc::new(
            IntegrationTiledSource::new(
                rows,
                DataRevisions::default(),
                1,
                runtime.clone(),
                loader,
                Arc::new(ImmediateClock),
                Arc::new(ZeroJitter),
                config,
            )
            .unwrap(),
        )
    };
    slot.set(IntegrationSourceSlot(Some(Arc::clone(&source))));
    harness.pump();
    source
}

fn find_integration_table(element: &dyn AnyElement) -> Option<&TableElement> {
    if let Some(table) = element.as_any().downcast_ref::<TableElement>() {
        return Some(table);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_integration_table(child.as_ref()))
}

fn integration_table(harness: &mut Harness) -> &TableElement {
    find_integration_table(
        harness
            .container_mut()
            .reconciler()
            .root()
            .expect("large tiled integration fixture has a root"),
    )
    .expect("large tiled integration fixture contains one Table")
}

fn attach_integration_source(
    harness: &mut Harness,
    slot: &Observable<IntegrationSourceSlot>,
    loader: Arc<dyn TableTileLoader<String, u64, u64>>,
) -> Arc<IntegrationTiledSource> {
    let runtime = harness.container_mut().runtime_context().clone();
    let mut config = test_config(128, 1);
    config.max_retries = 0;
    let source = {
        let _runtime_guard = runtime.enter();
        Arc::new(
            IntegrationTiledSource::new(
                TableIndex::new(20),
                DataRevisions::default(),
                1,
                runtime.clone(),
                loader,
                Arc::new(ImmediateClock),
                Arc::new(ZeroJitter),
                config,
            )
            .unwrap(),
        )
    };
    slot.set(IntegrationSourceSlot(Some(Arc::clone(&source))));
    harness.pump();
    source
}

fn drive_harness_until(harness: &mut Harness, mut predicate: impl FnMut() -> bool) {
    for _ in 0..128 {
        if predicate() {
            return;
        }
        harness.advance_time(Duration::from_millis(1));
        harness.pump();
    }
    panic!("tiled Table harness did not reach the expected state");
}

fn take_harness_loader_start(
    harness: &mut Harness,
    starts: &mut mpsc::Receiver<PendingBatch>,
) -> PendingBatch {
    for _ in 0..128 {
        match starts.try_recv() {
            Ok(pending) => return pending,
            Err(mpsc::error::TryRecvError::Empty) => {
                harness.advance_time(Duration::from_millis(1));
                harness.pump();
            }
            Err(mpsc::error::TryRecvError::Disconnected) => {
                panic!("tiled Table loader start channel disconnected")
            }
        }
    }
    panic!("tiled Table did not start its loader request");
}

fn integration_cell(harness: &Harness) -> (String, Rect) {
    let (identity, cell) = harness
        .realized_grid_cells_by_identity()
        .into_iter()
        .find(|(_, cell)| cell.row == TableIndex::ZERO && cell.col == TableIndex::ZERO)
        .expect("Table realizes body cell (0, 0)");
    let bounds = harness
        .bounds_of(cell.element_id)
        .expect("realized Table cell has bounds");
    (identity, bounds)
}

#[test]
fn tiled_source_public_geometry_and_defaults_are_available() {
    let shape = TileShape::new(128, 16).expect("default tile shape is valid");
    let coordinate = TileCoordinate::new(78, 31);
    let config = TiledSourceConfig::default();

    assert_eq!(shape.rows, 128);
    assert_eq!(shape.columns, 16);
    assert_eq!(coordinate.row_tile, 78);
    assert_eq!(coordinate.column_tile, 31);
    assert_eq!(config.shape, shape);
}

#[test]
fn demand_window_authorizes_three_exact_rectangles_per_priority() {
    let region = |row: u64, column: u64| {
        CellRange::new(
            AxisRange::from_u64(row, row + 1).unwrap(),
            AxisRange::from_u64(column, column + 1).unwrap(),
        )
    };
    let three = TableDemandWindow::new(
        DemandPriority::Visible,
        smallvec![region(0, 0), region(2, 2), region(4, 4)],
    )
    .expect("frozen, scrolling, and active-cell rectangles share one demand tier");
    assert_eq!(three.regions().len(), 3);
    assert!(
        TableDemandWindow::new(
            DemandPriority::Visible,
            smallvec![region(0, 0), region(2, 2), region(4, 4), region(6, 6)],
        )
        .is_err()
    );
}

#[tokio::test]
async fn demand_projection_authorization_rejects_before_latest_replacement() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_selector_units_per_intent = 3;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let release_worker = source.block_worker_for_test().await.unwrap();
    let lease = source.open_demand();
    let huge_region = CellRange::new(
        AxisRange::from_u64(0, 1).unwrap(),
        AxisRange::from_u64(0, u64::MAX).unwrap(),
    );
    let window = |priority| TableDemandWindow::new(priority, smallvec![huge_region]).unwrap();
    let compact = TableViewportDemand::new(
        1,
        1,
        window(DemandPriority::Visible),
        window(DemandPriority::Overscan),
        window(DemandPriority::Predicted),
        Arc::from([(TableIndex::ZERO, 10)]),
    )
    .unwrap();
    lease
        .publish(compact)
        .expect("huge logical range with a compact projection is authorized");
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the valid latest demand is queued while the worker is blocked");

    let over_authorized = TableViewportDemand::new(
        2,
        1,
        window(DemandPriority::Visible),
        window(DemandPriority::Overscan),
        window(DemandPriority::Predicted),
        Arc::from([
            (TableIndex::ZERO, 10),
            (TableIndex::new(1), 11),
            (TableIndex::new(2), 12),
            (TableIndex::new(3), 13),
        ]),
    )
    .unwrap();
    assert!(matches!(
        lease.publish(over_authorized),
        Err(error) if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));

    drop(release_worker);
    let pending = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("the prior compact demand starts")
        .expect("loader start channel remains live");
    assert_eq!(pending.batch.requests[0].demand_epoch, 1);
    assert_eq!(pending.batch.requests[0].key.columns.len(), 1);
}

#[tokio::test]
async fn zero_resource_bounds_are_rejected_at_construction() {
    let config = TiledSourceConfig {
        max_accounted_bytes: 0,
        ..TiledSourceConfig::default()
    };
    let result = TiledTableDataSource::<String, u64, u64>::new(
        kui::composites::TableIndex::new(1_000_000),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(NeverLoader),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    );

    assert!(matches!(result, Err(TableDataError { .. })));
}

#[tokio::test]
async fn retry_selector_units_are_rejected_before_worker_admission() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_selector_units_per_intent = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(4),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let receipt = source.retry(TableRetryRequest {
        token: IntentToken::new(77).unwrap(),
        data_generation: 1,
        rows: smallvec![
            AxisRange::from_u64(0, 1).unwrap(),
            AxisRange::from_u64(2, 3).unwrap(),
        ],
        columns: ChangedColumns::All,
    });
    assert!(matches!(
        receipt,
        IntentReceipt::Rejected { error, .. }
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
    assert_eq!(source.diagnostics().manual_retry_steps, 0);
}

#[tokio::test]
async fn derived_overflow_and_unsupported_tokio_capacities_reject_without_panic() {
    let product_overflow = TiledSourceConfig {
        max_queued: tokio::sync::Semaphore::MAX_PERMITS,
        max_batch_tiles: 9,
        max_tiles: 1,
        max_in_flight: 1,
        ..TiledSourceConfig::default()
    };
    let unsupported_permits = TiledSourceConfig {
        max_queued: 1,
        max_batch_tiles: 1,
        max_tiles: 1,
        max_in_flight: tokio::sync::Semaphore::MAX_PERMITS + 1,
        ..TiledSourceConfig::default()
    };

    let shape_accounting_overflow = TiledSourceConfig {
        shape: TileShape::new(u32::MAX, u32::MAX).unwrap(),
        max_queued: 1,
        max_batch_tiles: 1,
        max_tiles: 1,
        max_in_flight: 1,
        ..TiledSourceConfig::default()
    };
    let mut invalid = vec![
        product_overflow.clone(),
        unsupported_permits,
        shape_accounting_overflow,
    ];
    if usize::BITS == 64 {
        invalid.push(TiledSourceConfig {
            shape: TileShape::new(1, u32::MAX).unwrap(),
            max_queued: 1,
            max_batch_tiles: 1,
            max_tiles: (1_usize << 32) - 2,
            max_in_flight: 1,
            ..TiledSourceConfig::default()
        });
    }

    for config in invalid {
        let constructed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            TiledTableDataSource::<String, u64, u64>::new(
                TableIndex::new(10),
                DataRevisions::default(),
                1,
                RuntimeContext::new(tokio::runtime::Handle::current()),
                Arc::new(NeverLoader),
                Arc::new(ImmediateClock),
                Arc::new(ZeroJitter),
                config,
            )
        }));
        assert!(constructed.is_ok(), "invalid capacity must never panic");
        assert!(matches!(constructed.unwrap(), Err(TableDataError { .. })));
    }
}

#[tokio::test]
async fn one_tile_demand_starts_one_exact_loader_request() {
    let (request_tx, mut request_rx) = mpsc::channel(4);
    let config = test_config(4, 2);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1_000_000),
        DataRevisions::default(),
        7,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(RecordingLoader {
            requests: request_tx,
        }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();

    lease.publish(exact_demand(0..4, 0..2, 9, 7)).unwrap();

    let batch = tokio::time::timeout(Duration::from_secs(1), request_rx.recv())
        .await
        .expect("worker must reach loader without wall-clock sleeping")
        .expect("loader request channel remains open");
    assert_eq!(batch.requests.len(), 1);
    let request = &batch.requests[0];
    assert_eq!(request.demand_epoch, 9);
    assert_eq!(request.attempt_generation, 1);
    assert_eq!(request.priority, DemandPriority::Visible);
    assert_eq!(request.key.data_generation, 7);
    assert_eq!(request.key.coordinate, TileCoordinate::new(0, 0));
    assert_eq!(request.rows, AxisRange::from_u64(0, 4).unwrap());
    assert_eq!(
        request.key.columns.as_ref(),
        &[(TableIndex::new(0), 10), (TableIndex::new(1), 11)]
    );
    let diagnostics = source.diagnostics();
    assert_eq!(diagnostics.request_starts, 1);
    assert_eq!(diagnostics.tiles_requested, 1);
    assert_eq!(diagnostics.in_flight, 1);
}

#[tokio::test]
async fn relay_admission_is_bounded_rejects_without_task_and_recovers() {
    let runtime = RuntimeContext::new(tokio::runtime::Handle::current());
    let task_group = runtime.task_group();
    let config = TiledSourceConfig {
        max_queued: 1,
        ..TiledSourceConfig::default()
    };
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        DataRevisions::default(),
        1,
        runtime,
        Arc::new(NeverLoader),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let worker_tasks = task_group.tracked_task_count();

    let admitted = source.open_demand();
    assert_eq!(source.active_demand_relays_for_test(), 1);
    let after_admission = task_group.tracked_task_count();
    assert_eq!(after_admission, worker_tasks + 1);

    let rejected = source.open_demand();
    assert!(rejected.publish(exact_demand(0..1, 0..1, 1, 1)).is_err());
    assert_eq!(task_group.tracked_task_count(), after_admission);
    assert_eq!(source.active_demand_relays_for_test(), 1);
    assert_eq!(source.diagnostics().budget_rejections, 1);

    drop(admitted);
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.active_demand_relays_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("released relay must leave without sleeping");

    let recovered = source.open_demand();
    assert_eq!(source.active_demand_relays_for_test(), 1);
    assert!(recovered.publish(exact_demand(0..1, 0..1, 2, 1)).is_ok());
}

#[tokio::test]
async fn lease_id_exhaustion_rejects_without_relay_task_or_wrap() {
    let runtime = RuntimeContext::new(tokio::runtime::Handle::current());
    let task_group = runtime.task_group();
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        DataRevisions::default(),
        1,
        runtime,
        Arc::new(NeverLoader),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        TiledSourceConfig::default(),
    )
    .unwrap();
    source.set_next_lease_id_for_test(u64::MAX);
    let worker_tasks = task_group.tracked_task_count();
    let initial_failures = source.diagnostics().terminal_failures;

    for attempt in 1..=2 {
        let rejected = source.open_demand();
        assert_eq!(task_group.tracked_task_count(), worker_tasks);
        assert_eq!(source.active_demand_relays_for_test(), 0);
        assert_eq!(source.next_lease_id_for_test(), u64::MAX);
        assert_eq!(
            source.diagnostics().terminal_failures,
            initial_failures + attempt
        );
        assert_eq!(source.diagnostics().budget_rejections, 0);
        assert!(
            rejected
                .publish(exact_demand(0..1, 0..1, attempt, 1))
                .is_err(),
            "an exhausted source must return an already-released lease"
        );
    }

    assert_eq!(
        source.worker_metadata_for_test().await.unwrap().live_leases,
        0
    );
}

#[tokio::test]
async fn valid_completion_publishes_ready_row_major_snapshot_and_one_change() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let config = test_config(2, 2);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        3,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let (change_tx, mut change_rx) = mpsc::channel(2);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            change_tx
                .try_send(change)
                .expect("test change channel has bounded capacity");
        }))
        .unwrap()
        .subscription;
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..2, 1, 3)).unwrap();
    let pending = start_rx.recv().await.expect("one loader start");
    assert_eq!(pending.batch.requests.len(), 1);
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "ready",
                128
            )]))
            .is_ok(),
        "worker retains loader response"
    );

    let change = tokio::time::timeout(Duration::from_secs(1), change_rx.recv())
        .await
        .expect("completion must publish without sleeping")
        .expect("source binding remains live");
    assert!(matches!(
        change,
        TableChangeSet::Data(ref data)
            if matches!(
                &data.kind,
                DataChangeKind::Cells { rows, columns: ChangedColumns::Keys(keys) }
                    if rows.as_slice() == [AxisRange::from_u64(0, 2).unwrap()]
                        && keys.as_slice() == [10, 11]
            )
    ));
    let snapshot = source.snapshot();
    assert_eq!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(1_000)
    );
    assert!(matches!(
        snapshot.cell(TableIndex::new(1), TableIndex::new(1), &11),
        TableLoadState::Ready(value) if value == "ready:1:11"
    ));
    assert_eq!(source.diagnostics().current_tiles, 1);
    assert_eq!(
        source.diagnostics().current_accounted_bytes,
        accounted_tile_bytes(2, 2, 128)
    );
}

#[tokio::test]
async fn adjacent_tiles_coalesce_into_one_bounded_loader_batch() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..4, 0..1, 1, 1)).unwrap();

    let pending = start_rx.recv().await.expect("one loader start");
    assert_eq!(pending.batch.requests.len(), 2);
    assert_eq!(
        pending
            .batch
            .requests
            .iter()
            .map(|request| request.key.coordinate)
            .collect::<Vec<_>>(),
        [TileCoordinate::new(0, 0), TileCoordinate::new(1, 0)]
    );
    assert_eq!(
        pending
            .batch
            .requests
            .iter()
            .map(|request| request.attempt_generation)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    let diagnostics = source.diagnostics();
    assert_eq!(diagnostics.request_starts, 1);
    assert_eq!(diagnostics.tiles_requested, 2);
    assert_eq!(diagnostics.coalesced_requests, 1);
    assert_eq!(diagnostics.in_flight, 1);
}

#[tokio::test]
async fn malformed_member_rejects_the_entire_batch_atomically() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let (change_tx, mut change_rx) = mpsc::channel(2);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            change_tx
                .try_send(change)
                .expect("one atomic batch change fits the test channel");
        }))
        .unwrap()
        .subscription;
    let lease = source.open_demand();
    lease.publish(exact_demand(0..4, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("one coalesced loader start");
    let first = ready_tile(&pending.batch.requests[0], "must-not-publish", 64);
    let mut malformed = ready_tile(&pending.batch.requests[1], "invalid", 64);
    malformed.cells = Arc::from([]);
    assert!(pending.respond.send(Ok(vec![first, malformed])).is_ok());

    tokio::time::timeout(Duration::from_secs(1), change_rx.recv())
        .await
        .expect("invalid batch must publish one error transition")
        .expect("source binding remains live");
    let snapshot = source.snapshot();
    for row in [TableIndex::ZERO, TableIndex::new(2)] {
        assert!(matches!(
            snapshot.cell(row, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ));
    }
    assert_eq!(source.diagnostics().current_tiles, 0);
    assert_eq!(source.diagnostics().current_accounted_bytes, 0);
}

#[tokio::test]
async fn malformed_obsolete_batch_member_cannot_poison_current_sibling() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(1, 1);
    config.max_in_flight = 2;
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let old = start_rx.recv().await.expect("two-tile batch starts");
    assert_eq!(old.batch.requests.len(), 2);

    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(411).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
            columns: ChangedColumns::Keys(smallvec![10]),
        }),
        IntentReceipt::Accepted { .. }
    ));
    let replacement = start_rx.recv().await.expect("replacement member starts");
    assert_eq!(replacement.batch.requests.len(), 1);
    assert!(
        replacement
            .respond
            .send(Ok(vec![ready_tile(
                &replacement.batch.requests[0],
                "replacement",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "replacement:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement member becomes current");

    let mut malformed_obsolete = ready_tile(&old.batch.requests[0], "obsolete", 1);
    malformed_obsolete.cells = Arc::from([]);
    let current_sibling = ready_tile(&old.batch.requests[1], "sibling", 1);
    assert!(
        old.respond
            .send(Ok(vec![malformed_obsolete, current_sibling]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::new(1), TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "sibling:1:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("current sibling validates independently");
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "replacement:0:10"
    ));
}

#[tokio::test]
async fn wrong_attempt_extra_for_obsolete_original_member_rejects_current_batch_subset() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(1, 1);
    config.max_in_flight = 2;
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let old = start_rx.recv().await.expect("two-tile batch starts");
    assert_eq!(old.batch.requests.len(), 2);

    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(451).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
            columns: ChangedColumns::Keys(smallvec![10]),
        }),
        IntentReceipt::Accepted { .. }
    ));
    let replacement = start_rx.recv().await.expect("replacement member starts");
    assert!(
        replacement
            .respond
            .send(Ok(vec![ready_tile(
                &replacement.batch.requests[0],
                "replacement",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "replacement:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement member becomes current");

    let mut wrong_attempt_extra = ready_tile(&old.batch.requests[0], "wrong-attempt", 1);
    wrong_attempt_extra.attempt_generation = wrong_attempt_extra
        .attempt_generation
        .checked_add(99)
        .unwrap();
    let current_sibling = ready_tile(&old.batch.requests[1], "must-reject", 1);
    assert!(
        old.respond
            .send(Ok(vec![wrong_attempt_extra, current_sibling]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::new(1), TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("an extra with a wrong original attempt rejects the current subset");
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "replacement:0:10"
    ));
}

#[tokio::test]
async fn duplicate_and_missing_batch_members_reject_atomically() {
    for case in ["duplicate", "missing"] {
        let (start_tx, mut start_rx) = mpsc::channel(2);
        let mut config = test_config(2, 1);
        config.max_batch_tiles = 2;
        let source = TiledTableDataSource::<String, u64, u64>::new(
            TableIndex::new(100),
            DataRevisions::default(),
            1,
            RuntimeContext::new(tokio::runtime::Handle::current()),
            Arc::new(ControlledLoader { starts: start_tx }),
            Arc::new(ImmediateClock),
            Arc::new(ZeroJitter),
            config,
        )
        .unwrap();
        let lease = source.open_demand();
        lease.publish(exact_demand(0..4, 0..1, 1, 1)).unwrap();
        let pending = start_rx.recv().await.expect("one two-member batch starts");
        let loaded = if case == "duplicate" {
            vec![
                ready_tile(&pending.batch.requests[0], "duplicate-a", 64),
                ready_tile(&pending.batch.requests[0], "duplicate-b", 64),
            ]
        } else {
            vec![ready_tile(&pending.batch.requests[0], "present", 64)]
        };
        assert!(pending.respond.send(Ok(loaded)).is_ok());

        tokio::time::timeout(Duration::from_secs(1), async {
            while !matches!(
                source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Error(ref error)
                    if error.kind == kui_table::TableErrorKind::InvalidSource
            ) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{case} batch rejection publishes atomically"));
        assert!(matches!(
            source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ));
        assert_eq!(source.diagnostics().current_tiles, 0);
    }
}

#[tokio::test]
async fn stale_data_generation_completion_cannot_replace_newer_snapshot() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let old = start_rx.recv().await.expect("generation one request");

    assert!(matches!(
        source.refresh(IntentToken::new(77).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.snapshot().demand_generation() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refresh generation must publish without sleeping");
    lease.publish(exact_demand(0..2, 0..1, 2, 2)).unwrap();
    let new = start_rx.recv().await.expect("generation two request");
    assert_eq!(new.batch.requests[0].attempt_generation, 2);
    assert!(
        new.respond
            .send(Ok(vec![ready_tile(&new.batch.requests[0], "new", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if matches!(
                source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "new:0:10"
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("new generation completion must publish");
    let _ = old
        .respond
        .send(Ok(vec![ready_tile(&old.batch.requests[0], "old", 64)]));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "new:0:10"
    ));
}

#[tokio::test]
async fn older_attempt_cannot_overwrite_newer_retry_in_one_generation() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        5,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 5)).unwrap();
    let first = start_rx.recv().await.expect("first attempt");
    let receipt = source.retry(TableRetryRequest {
        token: IntentToken::new(88).unwrap(),
        data_generation: 5,
        rows: smallvec![AxisRange::from_u64(0, 2).unwrap()],
        columns: ChangedColumns::Keys(smallvec![10]),
    });
    assert!(matches!(receipt, IntentReceipt::Accepted { .. }));
    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(1),
            receipt.completion().expect("accepted").settled()
        )
        .await
        .expect("the retry settles"),
        IntentState::Committed
    );
    let second = start_rx.recv().await.expect("retry attempt");
    assert_eq!(first.batch.requests[0].attempt_generation, 1);
    assert_eq!(second.batch.requests[0].attempt_generation, 2);
    assert!(
        second
            .respond
            .send(Ok(vec![ready_tile(&second.batch.requests[0], "newer", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if matches!(
                source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "newer:0:10"
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("newer retry must publish");
    assert!(
        first
            .respond
            .send(Ok(vec![ready_tile(&first.batch.requests[0], "older", 64)]))
            .is_ok()
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "newer:0:10"
    ));
    assert_eq!(source.diagnostics().retries, 1);
}

#[tokio::test]
async fn reordered_projection_never_returns_old_projection_cells() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 2);
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        9,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(projected_demand(
            0..2,
            0..2,
            1,
            9,
            Arc::from([(TableIndex::new(0), 10), (TableIndex::new(1), 11)]),
        ))
        .unwrap();
    let old = start_rx.recv().await.expect("old projection request");
    assert!(
        old.respond
            .send(Ok(vec![ready_tile(&old.batch.requests[0], "old", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::new(1), &11),
            TableLoadState::Ready(_)
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("old projection must become ready");

    lease
        .publish(projected_demand(
            0..2,
            0..2,
            2,
            9,
            Arc::from([(TableIndex::new(0), 11), (TableIndex::new(1), 10)]),
        ))
        .unwrap();
    let new = start_rx.recv().await.expect("reordered projection request");
    assert_eq!(
        new.batch.requests[0].key.columns.as_ref(),
        &[(TableIndex::new(0), 11), (TableIndex::new(1), 10)]
    );
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::new(1), &11),
        TableLoadState::Loading | TableLoadState::Stale(_)
    ));
}

#[tokio::test]
async fn viewport_epoch_change_reuses_exact_generation_projection_tile() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        4,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 4)).unwrap();
    let first = start_rx.recv().await.expect("initial request");
    assert!(
        first
            .respond
            .send(Ok(vec![ready_tile(&first.batch.requests[0], "cached", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(_)
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("initial tile must become ready");
    let starts = source.diagnostics().request_starts;

    lease.publish(exact_demand(0..2, 0..1, 2, 4)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().cache_hits == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("same exact cache identity must be observed");
    assert_eq!(source.diagnostics().request_starts, starts);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn oversize_tile_is_rejected_without_budget_overcommit() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_accounted_bytes = accounted_tile_bytes(2, 1, 64) - 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let (change_tx, mut change_rx) = mpsc::channel(2);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            change_tx.try_send(change).expect("one budget transition");
        }))
        .unwrap()
        .subscription;
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("oversize request starts");
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "oversize",
                64
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), change_rx.recv())
        .await
        .expect("oversize rejection must publish")
        .expect("source binding remains live");
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
    let diagnostics = source.diagnostics();
    assert_eq!(diagnostics.current_accounted_bytes, 0);
    assert_eq!(diagnostics.current_tiles, 0);
    assert_eq!(diagnostics.budget_rejections, 1);
}

#[tokio::test]
async fn visible_set_larger_than_tile_budget_fails_before_any_request() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..4, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("visible budget rejection must not wait for I/O");
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    for row in [TableIndex::ZERO, TableIndex::new(2)] {
        assert!(matches!(
            source.snapshot().cell(row, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::BudgetExceeded
        ));
    }
    assert_eq!(source.diagnostics().desired_tiles, 0);
    assert_eq!(source.diagnostics().current_tiles, 0);
}

#[tokio::test]
async fn repeated_manual_retry_commands_keep_one_exact_key_queued() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(1, 1);
    config.max_tiles = 2;
    config.max_in_flight = 1;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let failed = start_rx.recv().await.expect("first key starts");
    assert_eq!(failed.batch.requests[0].rows.start(), TableIndex::ZERO);
    assert!(
        failed
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "retry manually",
            )))
            .is_ok()
    );
    let blocker = start_rx.recv().await.expect("sibling occupies the permit");
    for token in [421, 422] {
        assert!(matches!(
            source.retry(TableRetryRequest {
                token: IntentToken::new(token).unwrap(),
                data_generation: 1,
                rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
                columns: ChangedColumns::Keys(smallvec![10]),
            }),
            IntentReceipt::Accepted { .. }
        ));
    }
    let metadata = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.queued_tiles == 1 {
                break metadata;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the cursorized retry selection reserves one exact queued key");
    assert_eq!(metadata.queued_tiles, 1);
    assert!(
        blocker
            .respond
            .send(Ok(vec![ready_tile(
                &blocker.batch.requests[0],
                "blocker",
                1
            )]))
            .is_ok()
    );
    let retry = start_rx.recv().await.expect("one exact retry starts");
    assert_eq!(retry.batch.requests[0].rows.start(), TableIndex::ZERO);
    assert!(
        retry
            .respond
            .send(Ok(vec![ready_tile(&retry.batch.requests[0], "retried", 1)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().in_flight != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .queued_tiles,
        0
    );
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().retries, 1);
    assert_eq!(source.diagnostics().request_starts, 3);
}

#[tokio::test]
async fn compact_resolved_index_bytes_participate_in_the_hard_cache_budget() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let (_, framework_structural_bytes, accounted_bytes) =
        tile_memory_accounting_for_test(2, 2, 5).unwrap();
    assert!(framework_structural_bytes > 0);
    let mut config = test_config(2, 2);
    config.max_tiles = 1;
    config.max_accounted_bytes = accounted_bytes - 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(2),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..2, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("2x2 tile starts");
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(&pending.batch.requests[0], "dense", 5)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("structural reservation rejects a declared-payload-only fitting tile");
    let diagnostics = source.diagnostics();
    assert_eq!(diagnostics.current_declared_payload_bytes, 0);
    assert_eq!(diagnostics.current_framework_structural_bytes, 0);
    assert_eq!(diagnostics.current_accounted_bytes, 0);
    assert_eq!(source.resolved_selector_slots_for_test(), 0);
    assert_eq!(source.resolved_owner_entries_for_test(), 0);
}

#[tokio::test]
async fn aggregate_visible_budget_across_leases_admits_candidate_all_or_none() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let first = source.open_demand();
    first.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let _first_request = start_rx.recv().await.expect("first lease is admitted");
    let second = source.open_demand();
    second.publish(exact_demand(2..4, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("aggregate lease budget is checked off-frame");
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().desired_tiles, 1);
    assert!(matches!(
        source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
}

#[tokio::test]
async fn cache_evicts_unpinned_tile_to_count_and_byte_budgets() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    config.max_accounted_bytes = accounted_tile_bytes(2, 1, 64);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let first = start_rx.recv().await.expect("first tile request");
    assert!(
        first
            .respond
            .send(Ok(vec![ready_tile(&first.batch.requests[0], "first", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first tile becomes cached");

    lease.publish(exact_demand(2..4, 0..1, 2, 1)).unwrap();
    let second = start_rx.recv().await.expect("second tile request");
    assert!(
        second
            .respond
            .send(Ok(vec![ready_tile(
                &second.batch.requests[0],
                "second",
                64
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().evictions != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("unpinned tile must be evicted");
    let diagnostics = source.diagnostics();
    assert_eq!(diagnostics.current_tiles, 1);
    assert_eq!(
        diagnostics.current_accounted_bytes,
        accounted_tile_bytes(2, 1, 64)
    );
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Loading
    ));
    assert!(matches!(
        source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "second:2:10"
    ));
}

#[tokio::test]
async fn cache_eviction_restarts_budget_failed_demand_under_loading_state() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(1, 1);
    config.max_tiles = 2;
    config.max_accounted_bytes = accounted_tile_bytes(1, 1, 64);
    config.max_in_flight = 2;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(3),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let origin = start_rx.recv().await.expect("cache origin starts");
    assert!(
        origin
            .respond
            .send(Ok(vec![ready_tile(
                &origin.batch.requests[0],
                "origin",
                64
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("origin enters the cache");

    lease.publish(exact_demand(1..3, 0..1, 2, 1)).unwrap();
    let mut starts = vec![
        start_rx.recv().await.expect("first replacement starts"),
        start_rx.recv().await.expect("second replacement starts"),
    ];
    starts.sort_by_key(|pending| pending.batch.requests[0].rows.start().get());
    let failed = starts.remove(0);
    let replacement = starts.remove(0);
    assert_eq!(failed.batch.requests[0].rows.start(), TableIndex::new(1));
    assert_eq!(
        replacement.batch.requests[0].rows.start(),
        TableIndex::new(2)
    );
    assert!(
        failed
            .respond
            .send(Ok(vec![ready_tile(
                &failed.batch.requests[0],
                "oversize",
                65
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::new(1), TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::BudgetExceeded
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("oversize desired tile records its budget failure");

    assert!(
        replacement
            .respond
            .send(Ok(vec![ready_tile(
                &replacement.batch.requests[0],
                "replacement",
                64
            )]))
            .is_ok()
    );
    let retry = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("eviction makes the failed key eligible exactly once")
        .expect("retry start channel remains open");
    assert_eq!(retry.batch.requests[0].rows.start(), TableIndex::new(1));
    let snapshot = source.snapshot();
    assert!(matches!(
        snapshot.row_key(TableIndex::new(1)),
        TableLoadState::Loading
    ));
    assert!(matches!(
        snapshot.cell(TableIndex::new(1), TableIndex::ZERO, &10),
        TableLoadState::Loading
    ));
}

#[tokio::test]
async fn snapshot_cell_and_row_key_lookup_do_not_scan_loaded_tiles() {
    let (start_tx, mut start_rx) = mpsc::channel(16);
    let mut config = test_config(1, 1);
    config.max_tiles = 64;
    config.max_accounted_bytes = accounted_tile_budget(1, 1, &[64; 64]);
    config.max_batch_tiles = 8;
    config.max_in_flight = 8;
    config.max_queued = 16;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1_000_000),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..64, 0..1, 1, 1)).unwrap();
    for _ in 0..8 {
        let pending = start_rx.recv().await.expect("eight bounded batches");
        let loaded = pending
            .batch
            .requests
            .iter()
            .map(|request| ready_tile(request, "indexed", 64))
            .collect();
        assert!(pending.respond.send(Ok(loaded)).is_ok());
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 64 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all bounded lookup fixtures become ready");

    let before = source.lookup_probe_count_for_test();
    let snapshot = source.snapshot();
    assert!(matches!(
        snapshot.cell(TableIndex::new(63), TableIndex::ZERO, &10),
        TableLoadState::Ready(_)
    ));
    assert!(matches!(
        snapshot.row_key(TableIndex::new(63)),
        TableLoadState::Ready(1_063)
    ));
    assert!(source.lookup_probe_count_for_test() - before <= 3);
    assert_eq!(
        source.secondary_index_entries_for_test(),
        source.resolved_selector_slots_for_test() + source.resolved_owner_entries_for_test()
    );
    assert!(
        source.resolved_structural_bytes_for_test()
            <= source.diagnostics().current_framework_structural_bytes / 2
    );
}

#[tokio::test]
async fn string_column_key_cell_lookup_is_allocation_free_after_warmup() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let source = TiledTableDataSource::<String, u64, String>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(StringKeyControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    let region = CellRange::new(
        AxisRange::from_u64(0, 1).unwrap(),
        AxisRange::from_u64(0, 1).unwrap(),
    );
    let stable_key = "stable-column-key-that-allocates-when-cloned".to_owned();
    let demand = TableViewportDemand::new(
        1,
        1,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![region]).unwrap(),
        Arc::from([(TableIndex::ZERO, stable_key.clone())]),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(demand).unwrap();
    let pending = start_rx.recv().await.expect("string-key tile starts");
    let request = &pending.batch.requests[0];
    assert!(
        pending
            .respond
            .send(Ok(vec![LoadedTile {
                key: request.key.clone(),
                attempt_generation: request.attempt_generation,
                rows: request.rows,
                row_keys: Arc::from([TableLoadState::Ready(1_000)]),
                columns: Arc::from([stable_key.clone()]),
                cells: Arc::from([TableLoadState::Ready("ready".to_owned())]),
                declared_payload_bytes: 64,
            }]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &stable_key),
            TableLoadState::Ready(value) if value == "ready"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("string-key fixture becomes ready");

    let snapshot = source.snapshot();
    let _ = std::hint::black_box(snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &stable_key));
    let before = kui::alloc_counter::AllocSnapshot::current_thread();
    for _ in 0..128 {
        let _ =
            std::hint::black_box(snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &stable_key));
    }
    let allocations = kui::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
    assert_eq!(
        allocations.allocs, 0,
        "borrowed String ColumnKey lookup must not allocate"
    );
}

#[tokio::test]
async fn evicted_canonical_row_origin_promotes_cached_sibling_projection() {
    let (start_tx, mut start_rx) = mpsc::channel(6);
    let mut config = test_config(2, 1);
    config.max_tiles = 2;
    config.max_accounted_bytes = accounted_tile_budget(2, 1, &[64, 64]);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();

    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let first = start_rx.recv().await.expect("first projection");
    assert!(
        first
            .respond
            .send(Ok(vec![ready_tile(&first.batch.requests[0], "a", 64)]))
            .is_ok()
    );
    while source.diagnostics().current_tiles != 1 {
        tokio::task::yield_now().await;
    }

    lease.publish(exact_demand(0..2, 1..2, 2, 1)).unwrap();
    let second = start_rx.recv().await.expect("sibling projection");
    assert!(
        second
            .respond
            .send(Ok(vec![ready_tile(&second.batch.requests[0], "b", 64)]))
            .is_ok()
    );
    while source.diagnostics().current_tiles != 2 {
        tokio::task::yield_now().await;
    }

    let hits = source.diagnostics().cache_hits;
    lease.publish(exact_demand(0..2, 0..1, 3, 1)).unwrap();
    while source.diagnostics().cache_hits == hits {
        tokio::task::yield_now().await;
    }
    lease.publish(exact_demand(2..4, 0..1, 4, 1)).unwrap();
    let third = start_rx.recv().await.expect("pressure tile");
    assert!(
        third
            .respond
            .send(Ok(vec![ready_tile(&third.batch.requests[0], "c", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().evictions != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("canonical origin must be evicted under pressure");

    assert!(matches!(
        source.snapshot().row_key(TableIndex::ZERO),
        TableLoadState::Ready(1_000)
    ));
    assert_eq!(
        source.secondary_index_entries_for_test(),
        source.resolved_selector_slots_for_test() + source.resolved_owner_entries_for_test()
    );
    assert!(
        source.resolved_structural_bytes_for_test()
            <= source.diagnostics().current_framework_structural_bytes / 2
    );
}

#[tokio::test]
async fn visible_and_overscan_survive_pressure_before_predicted() {
    let (start_tx, mut start_rx) = mpsc::channel(6);
    let mut config = test_config(2, 1);
    config.max_tiles = 2;
    config.max_accounted_bytes = accounted_tile_budget(2, 1, &[64, 64]);
    config.max_in_flight = 3;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(tiered_row_demand(1, 1)).unwrap();
    let mut pending = Vec::new();
    for _ in 0..3 {
        pending.push(start_rx.recv().await.expect("three priority starts"));
    }
    pending.sort_by_key(|batch| match batch.batch.requests[0].priority {
        DemandPriority::Visible => 0,
        DemandPriority::Overscan => 1,
        DemandPriority::Predicted => 2,
    });
    for (index, batch) in pending.into_iter().enumerate() {
        assert!(
            batch
                .respond
                .send(Ok(vec![ready_tile(
                    &batch.batch.requests[0],
                    ["visible", "overscan", "predicted"][index],
                    64,
                )]))
                .is_ok()
        );
        tokio::task::yield_now().await;
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().in_flight != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all priority completions settle");
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "visible:0:10"
    ));
    assert!(matches!(
        source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "overscan:2:10"
    ));
    assert!(!matches!(
        source
            .snapshot()
            .cell(TableIndex::new(4), TableIndex::ZERO, &10),
        TableLoadState::Ready(_)
    ));
    assert_eq!(source.diagnostics().current_tiles, 2);
}

#[tokio::test]
async fn later_higher_priority_demand_reclaims_lower_priority_cache() {
    let (start_tx, mut start_rx) = mpsc::channel(6);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    config.max_accounted_bytes = accounted_tile_bytes(2, 1, 64);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    for (index, priority) in [
        DemandPriority::Predicted,
        DemandPriority::Overscan,
        DemandPriority::Visible,
    ]
    .into_iter()
    .enumerate()
    {
        let row_start = u64::try_from(index).unwrap() * 2;
        lease
            .publish(single_priority_demand(
                priority,
                row_start..row_start + 2,
                u64::try_from(index + 1).unwrap(),
                1,
            ))
            .unwrap();
        let pending = start_rx.recv().await.expect("priority request starts");
        assert_eq!(pending.batch.requests[0].priority, priority);
        assert!(
            pending
                .respond
                .send(Ok(vec![ready_tile(
                    &pending.batch.requests[0],
                    ["predicted", "overscan", "visible"][index],
                    64,
                )]))
                .is_ok()
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if matches!(
                    source
                        .snapshot()
                        .cell(TableIndex::new(row_start), TableIndex::ZERO, &10),
                    TableLoadState::Ready(_)
                ) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("higher-priority completion becomes admitted");
    }
    assert!(matches!(
        source.snapshot().cell(TableIndex::new(4), TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "visible:4:10"
    ));
    assert_eq!(source.diagnostics().current_tiles, 1);
    assert_eq!(
        source.diagnostics().current_accounted_bytes,
        accounted_tile_bytes(2, 1, 64)
    );
    assert_eq!(source.diagnostics().evictions, 2);
}

#[tokio::test]
async fn later_visible_lease_preempts_earlier_saturated_predicted_work() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_queued = 2;
    config.max_in_flight = 1;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let speculative = source.open_demand();
    let visible = source.open_demand();
    speculative
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            0..4,
            1,
            1,
        ))
        .unwrap();
    let old = start_rx.recv().await.expect("predicted work starts first");
    assert_eq!(old.batch.requests[0].priority, DemandPriority::Predicted);

    visible.publish(exact_demand(10..11, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), old.cancellation.cancelled())
        .await
        .expect("later visible work preempts the saturated speculative batch");
    let promoted = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("visible work starts after speculative cancellation")
        .expect("loader start channel remains live");
    assert_eq!(promoted.batch.requests[0].priority, DemandPriority::Visible);
    assert_eq!(
        promoted.batch.requests[0].key.coordinate,
        TileCoordinate::new(10, 0)
    );
    assert_eq!(source.diagnostics().in_flight_high_water, 1);
}

#[tokio::test]
async fn preempted_manual_retry_releases_its_exact_owner_and_reschedules_once() {
    let (start_tx, mut start_rx) = mpsc::channel(6);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_queued = 2;
    config.max_in_flight = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(32),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let speculative = source.open_demand();
    speculative
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            0..1,
            1,
            1,
        ))
        .unwrap();
    let failed = start_rx.recv().await.expect("predicted attempt starts");
    assert!(
        failed
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "manual retry required",
            )))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_metadata_for_test().await.unwrap().failed_keys != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("permanent failure is installed");
    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(8_100).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
            columns: ChangedColumns::All,
        }),
        IntentReceipt::Accepted { .. }
    ));
    let manual = start_rx
        .recv()
        .await
        .expect("manual predicted retry starts");
    assert_eq!(manual.batch.requests[0].priority, DemandPriority::Predicted);

    let visible = source.open_demand();
    visible.publish(exact_demand(10..11, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), manual.cancellation.cancelled())
        .await
        .expect("visible demand preempts the manual predicted retry");
    let visible_request = start_rx.recv().await.expect("visible request starts");
    assert_eq!(visible_request.batch.requests[0].rows.start().get(), 10);
    assert!(
        visible_request
            .respond
            .send(Ok(vec![ready_tile(
                &visible_request.batch.requests[0],
                "visible",
                1,
            )]))
            .is_ok()
    );
    visible.suspend().unwrap();
    let rescheduled = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("preempted manual key is rescheduled")
        .expect("loader channel remains open");
    assert_eq!(rescheduled.batch.requests[0].rows.start().get(), 0);
    assert!(
        rescheduled
            .respond
            .send(Ok(vec![ready_tile(
                &rescheduled.batch.requests[0],
                "rescheduled",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let ready = matches!(
                source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "rescheduled:0:10"
            );
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if ready
                && metadata.latest_attempts == 0
                && metadata.active_batches == 0
                && metadata.queued_batches == 0
                && metadata.manual_retry_keys == 0
                && metadata.failed_keys == 0
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("rescheduled completion settles all request ownership metadata");
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().in_flight_high_water, 1);
    assert_eq!(source.diagnostics().request_starts, 4);
}

#[tokio::test]
async fn released_predicted_only_demand_cancels_obsolete_batch_and_pins() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let config = test_config(2, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            10..12,
            1,
            1,
        ))
        .unwrap();
    let pending = start_rx.recv().await.expect("predicted request starts");
    drop(lease);
    tokio::time::timeout(Duration::from_secs(1), pending.cancellation.cancelled())
        .await
        .expect("released speculative batch must cancel");
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().desired_tiles != 0
            || source.diagnostics().pinned_tiles != 0
            || source.diagnostics().canceled_requests != 1
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("released demand metadata must drain");
}

#[tokio::test]
async fn retryable_error_obeys_injected_backoff_and_retry_bound() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_retries = 1;
    config.initial_backoff = Duration::from_millis(25);
    config.max_backoff = Duration::from_millis(25);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ManualClock { delays: delay_tx }),
        Arc::new(OneJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let first = start_rx.recv().await.expect("first loader attempt");
    assert!(
        first
            .respond
            .send(Err(TableDataError::retryable("transient")))
            .is_ok()
    );
    let delay = tokio::time::timeout(Duration::from_secs(1), delay_rx.recv())
        .await
        .expect("retry must consult injected clock")
        .expect("manual clock stays open");
    assert_eq!(delay.duration, Duration::from_millis(25));
    assert!(delay.release.send(()).is_ok());
    let second = start_rx.recv().await.expect("bounded retry attempt");
    assert_eq!(second.batch.requests[0].attempt_generation, 2);
    assert!(
        second
            .respond
            .send(Ok(vec![ready_tile(
                &second.batch.requests[0],
                "retried",
                64
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "retried:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("bounded retry completion becomes ready");
    assert_eq!(source.diagnostics().retries, 1);
}

#[tokio::test]
async fn enormous_batch_policy_keeps_manual_retry_growth_lazy_and_worker_alive() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = usize::MAX / 16;
    config.max_selector_units_per_intent = 2;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .expect("the enormous batch policy is arithmetically valid");
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let failed = start_rx.recv().await.expect("initial request starts");
    assert!(
        failed
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "manual retry required",
            )))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_metadata_for_test().await.unwrap().failed_keys != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("permanent failure becomes retryable by intent");

    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(8_050).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
            columns: ChangedColumns::All,
        }),
        IntentReceipt::Accepted { .. }
    ));
    let retried = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("manual retry remains live without eager batch allocation")
        .expect("loader start channel remains live");
    assert_eq!(retried.batch.requests.len(), 1);
    assert!(
        retried
            .respond
            .send(Ok(vec![ready_tile(
                &retried.batch.requests[0],
                "lazy-retry",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let ready = matches!(
                source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "lazy-retry:0:10"
            );
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if ready
                && metadata.latest_attempts == 0
                && metadata.manual_retry_keys == 0
                && metadata.failed_keys == 0
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("lazy manual retry settles without killing the worker");
}

#[tokio::test]
async fn automatic_retry_survives_full_active_and_queued_capacity() {
    let (start_tx, mut start_rx) = mpsc::channel(8);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 3;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_retries = 1;
    config.initial_backoff = Duration::from_millis(10);
    config.max_backoff = Duration::from_millis(10);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ManualClock { delays: delay_tx }),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..3, 0..1, 1, 1)).unwrap();

    let first = start_rx.recv().await.expect("first row starts");
    assert_eq!(first.batch.requests[0].rows.start().get(), 0);
    let first_attempt = first.batch.requests[0].attempt_generation;
    assert!(
        first
            .respond
            .send(Err(TableDataError::retryable("retry while saturated")))
            .is_ok()
    );
    let delay = delay_rx.recv().await.expect("retry delay is armed");
    let second = start_rx
        .recv()
        .await
        .expect("second row drains from the queue");
    assert_eq!(second.batch.requests[0].rows.start().get(), 1);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.active_batches == 1
                && metadata.queued_batches == 1
                && metadata.scheduled_retries == 1
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("one active and one queued batch saturate retry admission");

    assert!(delay.release.send(()).is_ok());
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(
        source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .scheduled_retries,
        1,
        "failed queue admission must retain retry authorization",
    );

    assert!(
        second
            .respond
            .send(Ok(vec![
                ready_tile(&second.batch.requests[0], "second", 1,)
            ]))
            .is_ok()
    );
    let third = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("queued third row starts after capacity drains")
        .expect("loader start channel remains live");
    assert_eq!(third.batch.requests[0].rows.start().get(), 2);
    assert!(
        third
            .respond
            .send(Ok(vec![ready_tile(&third.batch.requests[0], "third", 1,)]))
            .is_ok()
    );
    let retry = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("retained retry eventually starts")
        .expect("loader start channel remains live");
    assert_eq!(retry.batch.requests[0].rows.start().get(), 0);
    assert!(retry.batch.requests[0].attempt_generation > first_attempt);
    assert_eq!(source.diagnostics().retries, 1);
}

#[tokio::test]
async fn preempted_automatic_retry_clears_authorization_and_reschedules_once() {
    let (start_tx, mut start_rx) = mpsc::channel(6);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_queued = 2;
    config.max_in_flight = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    config.max_retries = 1;
    config.initial_backoff = Duration::from_millis(10);
    config.max_backoff = Duration::from_millis(10);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(32),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ManualClock { delays: delay_tx }),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let speculative = source.open_demand();
    speculative
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            0..1,
            1,
            1,
        ))
        .unwrap();
    let failed = start_rx.recv().await.expect("predicted attempt starts");
    let failed_attempt = failed.batch.requests[0].attempt_generation;
    assert!(
        failed
            .respond
            .send(Err(TableDataError::retryable("automatic retry required")))
            .is_ok()
    );
    let delay = tokio::time::timeout(Duration::from_secs(1), delay_rx.recv())
        .await
        .expect("automatic retry delay is armed")
        .expect("manual clock remains live");
    assert!(delay.release.send(()).is_ok());
    let automatic = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("automatic predicted retry starts")
        .expect("loader start channel remains live");
    assert_eq!(
        automatic.batch.requests[0].priority,
        DemandPriority::Predicted
    );
    assert!(automatic.batch.requests[0].attempt_generation > failed_attempt);

    let visible = source.open_demand();
    visible.publish(exact_demand(10..11, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), automatic.cancellation.cancelled())
        .await
        .expect("visible demand preempts the automatic predicted retry");
    let visible_request = start_rx.recv().await.expect("visible request starts");
    assert_eq!(visible_request.batch.requests[0].rows.start().get(), 10);
    assert!(
        visible_request
            .respond
            .send(Ok(vec![ready_tile(
                &visible_request.batch.requests[0],
                "visible",
                1,
            )]))
            .is_ok()
    );
    visible.suspend().unwrap();
    let rescheduled = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("preempted automatic key is rescheduled")
        .expect("loader start channel remains live");
    assert_eq!(rescheduled.batch.requests[0].rows.start().get(), 0);
    assert!(
        rescheduled
            .respond
            .send(Ok(vec![ready_tile(
                &rescheduled.batch.requests[0],
                "rescheduled-automatic",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let ready = matches!(
                source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "rescheduled-automatic:0:10"
            );
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if ready
                && metadata.latest_attempts == 0
                && metadata.active_batches == 0
                && metadata.queued_batches == 0
                && metadata.retry_counts == 0
                && metadata.scheduled_retries == 0
                && metadata.scheduled_retry_deadlines == 0
                && metadata.failed_keys == 0
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("rescheduled completion settles automatic retry authorization");
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().retries, 1);
    assert_eq!(source.diagnostics().request_starts, 4);
    assert_eq!(source.diagnostics().in_flight_high_water, 1);
}

#[tokio::test]
async fn retry_error_rebase_never_resamples_jitter_or_extends_its_deadline() {
    const MEMBERS: usize = 16;
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let now_calls = Arc::new(AtomicUsize::new(0));
    let jitter_calls = Arc::new(AtomicUsize::new(0));
    let mut config = test_config(1, 1);
    config.max_tiles = MEMBERS;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = MEMBERS;
    config.max_work_units_per_turn = 1;
    config.max_retries = 1;
    config.initial_backoff = Duration::from_millis(50);
    config.max_backoff = Duration::from_millis(50);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(CountingClock {
            origin: test_clock_now(),
            now_calls: Arc::clone(&now_calls),
            delays: delay_tx,
        }),
        Arc::new(CountingJitter {
            calls: Arc::clone(&jitter_calls),
        }),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    let base = exact_demand(0..MEMBERS as u64, 0..1, 1, 1);
    lease.publish(base.clone()).unwrap();
    let pending = start_rx.recv().await.expect("one coalesced batch starts");
    assert_eq!(pending.batch.requests.len(), MEMBERS);
    assert!(
        pending
            .respond
            .send(Err(TableDataError::retryable("rebase deterministic retry")))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while jitter_calls.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("ErrorApply samples its first member before drift");

    lease
        .publish(
            base.with_epoch(2)
                .unwrap()
                .with_motion(
                    DemandDirection::Positive,
                    1.0,
                    DemandDirection::Stationary,
                    0.0,
                )
                .unwrap(),
        )
        .unwrap();
    let delay = tokio::time::timeout(Duration::from_secs(1), delay_rx.recv())
        .await
        .expect("rebased ErrorApply commits one retry timer")
        .expect("counting clock remains connected");
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.scheduled_retries == MEMBERS && metadata.latest_attempts == 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all retry decisions commit and completion cleanup finishes");

    assert_eq!(now_calls.load(Ordering::Relaxed), 1);
    assert_eq!(jitter_calls.load(Ordering::Relaxed), MEMBERS);
    assert_eq!(
        delay.duration,
        Duration::from_millis(50),
        "rebase must retain the original absolute retry origin",
    );
    assert_eq!(source.diagnostics().request_starts, 1);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn p1_prune_authorizes_removed_retry_metadata_until_the_cursor_reaches_it() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_work_units_per_turn = 1;
    config.max_retries = 1;
    config.initial_backoff = Duration::from_secs(1);
    config.max_backoff = Duration::from_secs(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ManualClock { delays: delay_tx }),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let first = start_rx.recv().await.expect("one request starts");
    assert!(
        first
            .respond
            .send(Err(TableDataError::retryable("retain metadata for prune")))
            .is_ok()
    );
    let delay = delay_rx.recv().await.expect("retry wait is armed");
    let before = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(before.desired_tiles, 1);
    assert_eq!(before.retry_counts, 1);
    assert_eq!(before.scheduled_retries, 1);

    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.desired_tiles == 0
                && metadata.retry_counts == 0
                && metadata.scheduled_retries == 0
                && metadata.scheduled_retry_deadlines == 0
                && metadata.failed_keys == 0
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("P=1 prune removes metadata after the desired-root install");
    assert!(delay.release.send(()).is_err());
}

#[tokio::test]
async fn automatic_retry_uses_current_epoch_and_promoted_priority() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_retries = 1;
    config.initial_backoff = Duration::from_millis(10);
    config.max_backoff = Duration::from_millis(10);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ManualClock { delays: delay_tx }),
        Arc::new(OneJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            0..2,
            1,
            1,
        ))
        .unwrap();
    let first = start_rx.recv().await.expect("predicted attempt starts");
    assert_eq!(first.batch.requests[0].priority, DemandPriority::Predicted);
    assert!(
        first
            .respond
            .send(Err(TableDataError::retryable("promote during backoff")))
            .is_ok()
    );
    let delay = delay_rx.recv().await.expect("retry delay is scheduled");

    lease.publish(exact_demand(0..2, 0..1, 2, 1)).unwrap();
    assert!(delay.release.send(()).is_ok());
    let retry = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("automatic retry starts")
        .expect("loader start channel remains live");
    assert_eq!(retry.batch.requests[0].demand_epoch, 2);
    assert_eq!(retry.batch.requests[0].priority, DemandPriority::Visible);
}

#[tokio::test]
async fn retry_backoff_doubles_caps_and_stops_at_max_retries() {
    let (start_tx, mut start_rx) = mpsc::channel(5);
    let (delay_tx, mut delay_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_retries = 3;
    config.initial_backoff = Duration::from_millis(10);
    config.max_backoff = Duration::from_millis(25);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ManualClock { delays: delay_tx }),
        Arc::new(OneJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let mut pending = start_rx.recv().await.expect("initial attempt starts");
    for (retry_index, expected_delay) in [10, 20, 25].into_iter().enumerate() {
        assert!(
            pending
                .respond
                .send(Err(TableDataError::retryable("bounded exponential")))
                .is_ok()
        );
        let delay = delay_rx.recv().await.expect("authorized retry delay");
        assert_eq!(delay.duration, Duration::from_millis(expected_delay));
        assert!(delay.release.send(()).is_ok());
        pending = start_rx.recv().await.expect("authorized retry starts");
        assert_eq!(
            pending.batch.requests[0].attempt_generation,
            u64::try_from(retry_index + 2).unwrap()
        );
    }
    assert!(
        pending
            .respond
            .send(Err(TableDataError::retryable("retry bound exhausted")))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::Retryable
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("exhausted retry publishes final error");
    assert!(matches!(
        delay_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().retries, 3);
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.retry_counts, 0);
    assert_eq!(metadata.scheduled_retries, 0);
    assert_eq!(metadata.latest_attempts, 0);
    assert_eq!(metadata.active_batches, 0);
}

#[tokio::test]
async fn permanent_error_and_zero_retry_bound_never_schedule_delay() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_retries = 0;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ManualClock { delays: delay_tx }),
        Arc::new(OneJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let permanent = start_rx.recv().await.expect("permanent attempt");
    assert!(
        permanent
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "permanent",
            )))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::Permanent
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("permanent error publishes");

    lease.publish(exact_demand(2..4, 0..1, 2, 1)).unwrap();
    let exhausted = start_rx.recv().await.expect("zero-bound retryable attempt");
    assert!(
        exhausted
            .respond
            .send(Err(TableDataError::retryable("no retries authorized")))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::Retryable
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("retry exhaustion publishes original classification");
    assert!(matches!(
        delay_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().retries, 0);
}

#[tokio::test]
async fn final_source_drop_cancels_visible_loader_and_relay_tasks() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let config = test_config(2, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("visible request starts");
    assert!(
        !pending.cancellation.is_cancelled(),
        "the visible batch remains live before source shutdown"
    );
    drop(source);
    tokio::time::timeout(Duration::from_secs(1), pending.cancellation.cancelled())
        .await
        .expect("final source drop must cancel loader task");
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(&pending.batch.requests[0], "late", 64)]))
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while lease.publish(exact_demand(0..2, 0..1, 2, 1)).is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("relay exit closes its retained demand lease");
}

#[tokio::test]
async fn authorized_large_demand_planning_yields_at_configured_turn_bound() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 8;
    config.max_in_flight = 2;
    config.max_queued = 1;
    config.max_batch_tiles = 8;
    config.max_work_units_per_turn = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(u64::MAX),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(predicted_row_demand(0..1, 0..8, 1, 1))
        .unwrap();

    let first = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("bounded planning must complete without wall-clock sleeping")
        .expect("visible batch starts");
    let second = start_rx.recv().await.expect("predicted batch starts");
    assert_eq!(first.batch.requests.len() + second.batch.requests.len(), 8);
    assert_eq!(
        source.diagnostics().planning_yields,
        19,
        "preflight, coordinate, visible-finalization, and phase transitions share turn fuel"
    );
}

#[tokio::test]
async fn planning_chunk_interleaves_tombstone_before_obsolete_io() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 8;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            0..8,
            1,
            1,
        ))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().planning_yields == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first bounded planning chunk completes");

    let release_worker = source.block_worker_for_test().await.unwrap();
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone is queued while planning is between chunks");
    drop(release_worker);
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert_eq!(source.diagnostics().request_starts, 0);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn p1_batch_sealing_is_superseded_before_any_obsolete_loader_io() {
    const MEMBERS: u64 = 64;
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = MEMBERS as usize;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = MEMBERS as usize;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            0..MEMBERS,
            1,
            1,
        ))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().batch_start_steps < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("P=1 batch sealing begins one member per worker turn");
    assert_eq!(source.diagnostics().request_starts, 0);

    let release_worker = source.block_worker_for_test().await.unwrap();
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone queues while the private batch is only partly sealed");
    drop(release_worker);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.desired_tiles == 0 && metadata.latest_attempts == 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("superseded batch and replacement empty plan settle");
    assert_eq!(source.diagnostics().request_starts, 0);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn pure_epoch_update_preserves_the_queue_and_seals_the_newest_epoch() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 2;
    config.max_in_flight = 1;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(2),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    let base = exact_demand(0..2, 0..1, 1, 1);
    let newest = base.with_epoch(9).unwrap();
    lease.publish(base).unwrap();
    let first = start_rx.recv().await.expect("first epoch member starts");
    assert_eq!(first.batch.requests[0].demand_epoch, 1);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if source
                .worker_metadata_for_test()
                .await
                .is_ok_and(|metadata| metadata.queued_tiles == 1)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("second member remains queued");
    lease.publish(newest).unwrap();
    assert!(
        first
            .respond
            .send(Ok(vec![ready_tile(&first.batch.requests[0], "first", 1)]))
            .is_ok()
    );
    let second = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("preserved queued member starts")
        .expect("loader channel remains open");
    assert_eq!(second.batch.requests[0].demand_epoch, 9);
    assert!(
        second
            .respond
            .send(Ok(vec![ready_tile(&second.batch.requests[0], "second", 1)]))
            .is_ok()
    );
    assert_eq!(source.diagnostics().request_starts, 2);
}

#[tokio::test]
async fn p1_stale_queue_drain_never_readmits_after_mid_drain_policy_change() {
    const QUEUED: u64 = 64;
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = (QUEUED + 1) as usize;
    config.max_in_flight = 1;
    config.max_queued = 2;
    config.max_batch_tiles = QUEUED as usize;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(QUEUED + 1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let visible = source.open_demand();
    visible.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let speculative = source.open_demand();
    speculative
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            1..QUEUED + 1,
            1,
            1,
        ))
        .unwrap();
    let blocker = start_rx.recv().await.expect("visible blocker starts");
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if source
                .worker_metadata_for_test()
                .await
                .is_ok_and(|metadata| metadata.queued_tiles == QUEUED as usize)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("large speculative batch is queued");
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().queued_high_water == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the reserved speculative admission reaches the concrete queue");
    assert!(
        blocker
            .respond
            .send(Ok(vec![ready_tile(
                &blocker.batch.requests[0],
                "visible",
                1
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().queued_drain_steps < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("at least one queued key is removed before drift");
    let release_worker = source.block_worker_for_test().await.unwrap();
    speculative.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() == 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone is queued while the partially drained batch is frozen");
    drop(release_worker);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.queued_tiles == 0 && metadata.desired_tiles == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("stale drain and replacement policy settle");
    assert_eq!(source.diagnostics().request_starts, 1);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn retry_waiting_for_policy_b_is_canceled_by_policy_c_without_old_io() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(1, 1);
    config.max_tiles = 4;
    config.max_in_flight = 4;
    config.max_queued = 4;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(32),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let failed_lease = source.open_demand();
    failed_lease
        .publish(exact_demand(0..1, 0..1, 1, 1))
        .unwrap();
    let failed = start_rx.recv().await.expect("policy A starts");
    assert!(
        failed
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "policy A failed",
            )))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_metadata_for_test().await.unwrap().failed_keys != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("policy A failure becomes authoritative");

    let release_worker = source.block_worker_for_test().await.unwrap();
    let policy_b = source.open_demand();
    policy_b.publish(exact_demand(10..11, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() == 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("policy B command is queued");
    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(8_001).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
            columns: ChangedColumns::All,
        }),
        IntentReceipt::Accepted { .. }
    ));
    policy_b.publish(exact_demand(20..21, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() > 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("B, retry, and replacing C commands are all queued in order");
    drop(release_worker);

    let replacement = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("policy C member starts")
        .expect("loader channel remains open");
    assert_eq!(replacement.batch.requests[0].rows.start().get(), 20);
    assert!(
        replacement
            .respond
            .send(Ok(vec![ready_tile(
                &replacement.batch.requests[0],
                "replacement",
                1,
            )]))
            .is_ok()
    );
    assert_eq!(source.diagnostics().request_starts, 2);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn p1_maximum_rejected_region_index_is_superseded_before_stale_publication() {
    const LEASES: u64 = 8;
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = LEASES as usize;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(LEASES * 8),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let release_worker = source.block_worker_for_test().await.unwrap();
    let leases = (0..LEASES)
        .map(|lease_index| {
            let lease = source.open_demand();
            lease
                .publish(three_region_row_demand(lease_index * 8, 1, 1))
                .unwrap();
            lease
        })
        .collect::<Vec<_>>();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all maximum-region leases are queued");
    drop(release_worker);
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_index_steps < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("P=1 budget-index construction begins incrementally");
    assert_eq!(source.budget_error_region_count_for_test(), 0);

    let release_worker = source.block_worker_for_test().await.unwrap();
    for lease in &leases {
        lease.suspend().unwrap();
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all tombstones queue while the old private index is incomplete");
    drop(release_worker);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.desired_tiles == 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement empty policy settles");
    assert_eq!(source.budget_error_region_count_for_test(), 0);
    assert_eq!(source.diagnostics().budget_rejections, 0);
    assert_eq!(source.diagnostics().request_starts, 0);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn planning_commit_interleaves_tombstone_before_diff_install_and_scheduling() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 32;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(32),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..32, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().planning_commit_steps == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("resumable commit begins after bounded expansion");
    let release_worker = source.block_worker_for_test().await.unwrap();
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone queues while commit is paused");
    drop(release_worker);
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert_eq!(source.diagnostics().request_starts, 0);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn wide_active_projection_mutation_interleaves_tombstone_with_p1() {
    const COLUMNS: u64 = 64;
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, COLUMNS as u32);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    let (entered_barrier, release_worker) = source
        .install_active_mutation_barrier_for_test(1)
        .await
        .unwrap();
    lease
        .publish(projected_demand(
            0..1,
            0..COLUMNS,
            1,
            1,
            (0..COLUMNS)
                .map(|column| (TableIndex::new(column), 10_000 + column))
                .collect::<Vec<_>>()
                .into(),
        ))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), entered_barrier)
        .await
        .expect("wide active projection reaches the exact one-column barrier")
        .expect("active-mutation barrier sender remains live");

    assert_eq!(source.active_mutation_steps_for_test(), 1);
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone queues while the wide projection mutation is paused");
    drop(release_worker);
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert_eq!(source.diagnostics().request_starts, 0);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn planning_row_rebuild_and_material_diff_interleave_tombstone_with_p1() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(64, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(64),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..64, 0..1, 1, 1)).unwrap();
    let initial = start_rx.recv().await.expect("cache origin starts");
    assert!(
        initial
            .respond
            .send(Ok(vec![ready_tile(
                &initial.batch.requests[0],
                "wide-row",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cache origin becomes ready");
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .desired_tiles
            != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("origin projection is removed");

    let revisions = source.snapshot().revisions();
    let cache_hits = source.diagnostics().cache_hits;
    lease.publish(exact_demand(0..64, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().cache_hits == cache_hits {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cache-reuse commit reaches its row rebuild");
    let release_worker = source.block_worker_for_test().await.unwrap();
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone queues during row/material cursor work");
    drop(release_worker);
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert_eq!(source.snapshot().revisions(), revisions);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn completion_validation_interleaves_tombstone_without_partial_install() {
    const COLUMNS: u64 = 256;
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, COLUMNS as u32);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let wide_demand = |epoch| {
        projected_demand(
            0..1,
            0..COLUMNS,
            epoch,
            1,
            (0..COLUMNS)
                .map(|column| (TableIndex::new(column), 10_000 + column))
                .collect::<Vec<_>>()
                .into(),
        )
    };
    let lease = source.open_demand();
    lease.publish(wide_demand(1)).unwrap();
    let pending = start_rx.recv().await.expect("wide tile starts");
    let revisions = source.snapshot().revisions();
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "wide-completion",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().completion_validation_visits == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("completion validation begins in bounded worker turns");

    let release_worker = source.block_worker_for_test().await.unwrap();
    assert!(
        source.diagnostics().completion_validation_visits < COLUMNS,
        "the worker must inspect its mailbox before validating a whole wide tile"
    );
    assert_eq!(source.diagnostics().current_tiles, 0);
    assert_eq!(source.snapshot().revisions(), revisions);

    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone queues while completion validation is paused");
    drop(release_worker);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.desired_tiles == 0 && source.diagnostics().in_flight == 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("superseded completion and tombstone settle");
    assert_eq!(
        source.diagnostics().current_tiles,
        1,
        "a fully validated started-visible response must rebase as cache-only",
    );
    assert_eq!(source.snapshot().revisions(), revisions);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    let cache_hits = source.diagnostics().cache_hits;
    lease.publish(wide_demand(2)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().cache_hits == cache_hits
            || !matches!(
                source
                    .snapshot()
                    .cell(TableIndex::ZERO, TableIndex::ZERO, &10_000),
                TableLoadState::Ready(value) if value == "wide-completion:0:10000"
            )
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("later demand reuses the rebased cache-only completion");
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10_000),
        TableLoadState::Ready(value) if value == "wide-completion:0:10000"
    ));
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn repeated_policy_churn_eventually_rebases_one_retained_response_without_second_io() {
    const COLUMNS: u64 = 64;
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, COLUMNS as u32);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    let base = projected_demand(
        0..1,
        0..COLUMNS,
        1,
        1,
        (0..COLUMNS)
            .map(|column| (TableIndex::new(column), 30_000 + column))
            .collect::<Vec<_>>()
            .into(),
    );
    lease.publish(base.clone()).unwrap();
    let pending = start_rx.recv().await.expect("one wide request starts");
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "churned",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().completion_validation_visits == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("bounded validation begins before policy churn");

    for epoch in 2..=7 {
        let before = source.diagnostics().planning_commit_steps;
        let (direction, velocity) = if epoch % 2 == 0 {
            (DemandDirection::Positive, 1.0)
        } else {
            (DemandDirection::Negative, -1.0)
        };
        lease
            .publish(
                base.with_epoch(epoch)
                    .unwrap()
                    .with_motion(direction, velocity, DemandDirection::Stationary, 0.0)
                    .unwrap(),
            )
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while source.diagnostics().planning_commit_steps == before {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("each replacement policy reaches bounded planning");
    }
    lease.publish(base.with_epoch(8).unwrap()).unwrap();

    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &30_000),
            TableLoadState::Ready(value) if value == "churned:0:30000"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("retained completion eventually rebases after policy churn stops");
    assert_eq!(source.diagnostics().request_starts, 1);
    assert_eq!(source.diagnostics().current_tiles, 1);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn obsolete_started_visible_completion_is_cache_only_until_demanded_again() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(32),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let obsolete = start_rx.recv().await.expect("visible request starts");
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .desired_tiles
            != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("visible request becomes obsolete without cancellation");

    let (change_tx, mut change_rx) = mpsc::channel(2);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            change_tx.try_send(change).expect("bounded change channel");
        }))
        .unwrap()
        .subscription;
    let revisions = source.snapshot().revisions();
    assert!(
        obsolete
            .respond
            .send(Ok(vec![ready_tile(
                &obsolete.batch.requests[0],
                "cached-obsolete",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("obsolete visible result enters the bounded cache");
    assert_eq!(source.snapshot().revisions(), revisions);
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Loading
    ));
    assert!(matches!(
        change_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    let hits = source.diagnostics().cache_hits;
    lease.publish(exact_demand(0..1, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().cache_hits == hits {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("later demand reuses the obsolete visible cache entry");
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "cached-obsolete:0:10"
    ));
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn mixed_ready_and_budget_rejected_completion_publishes_once() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 2;
    config.max_accounted_bytes = accounted_tile_bytes(1, 1, 1);
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(32),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let (change_tx, mut change_rx) = mpsc::channel(2);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            change_tx.try_send(change).expect("bounded change channel");
        }))
        .unwrap()
        .subscription;
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("one coalesced batch starts");
    assert_eq!(pending.batch.requests.len(), 2);
    let loaded = pending
        .batch
        .requests
        .iter()
        .map(|request| ready_tile(request, "mixed", 1))
        .collect();
    assert!(pending.respond.send(Ok(loaded)).is_ok());

    tokio::time::timeout(Duration::from_secs(1), change_rx.recv())
        .await
        .expect("mixed completion publishes")
        .expect("observer remains subscribed");
    assert_eq!(source.snapshot().revisions().content, 1);
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(_)
    ));
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::new(1), TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        change_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn failed_visible_key_does_not_preempt_eligible_predicted_work() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(1, 1);
    config.max_tiles = 2;
    config.max_in_flight = 1;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(32),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let failed_lease = source.open_demand();
    failed_lease
        .publish(single_priority_demand(DemandPriority::Visible, 0..1, 1, 1))
        .unwrap();
    let failed = start_rx.recv().await.expect("visible request starts");
    assert!(
        failed
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "permanent fixture",
            )))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_metadata_for_test().await.unwrap().failed_keys != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("visible key becomes permanently failed");

    let predicted_lease = source.open_demand();
    predicted_lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            1..2,
            1,
            1,
        ))
        .unwrap();
    let predicted = start_rx.recv().await.expect("predicted request starts");
    let commit_steps = source.diagnostics().planning_commit_steps;
    failed_lease
        .publish(single_priority_demand(DemandPriority::Visible, 0..1, 2, 1))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().planning_commit_steps == commit_steps {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement plan reaches the commit");
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert!(
        !predicted.cancellation.is_cancelled(),
        "failed visible work is not eligible and cannot preempt active speculation"
    );
    assert_eq!(source.diagnostics().request_starts, 2);
}

#[tokio::test]
async fn sparse_projected_columns_do_not_walk_raw_predicted_column_range() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let visible = CellRange::new(
        AxisRange::from_u64(0, 1).unwrap(),
        AxisRange::from_u64(0, 1).unwrap(),
    );
    let predicted = CellRange::new(
        AxisRange::from_u64(0, 1).unwrap(),
        AxisRange::from_u64(0, u64::MAX).unwrap(),
    );
    let demand = TableViewportDemand::new(
        1,
        1,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![visible]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![visible]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![predicted]).unwrap(),
        Arc::from([(TableIndex::ZERO, 10)]),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(demand).unwrap();

    let pending = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("sparse projection planning is bounded by projected groups, not raw range")
        .expect("the one visible projected tile starts");
    assert_eq!(pending.batch.requests.len(), 1);
    assert_eq!(
        pending.batch.requests[0].key.coordinate,
        TileCoordinate::new(0, 0)
    );
}

#[tokio::test]
async fn projection_group_preprocessing_yields_to_a_tombstone() {
    const PROJECTED_COLUMNS: u64 = 4_096;
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, PROJECTED_COLUMNS as u32);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let region = CellRange::new(
        AxisRange::from_u64(0, 1).unwrap(),
        AxisRange::from_u64(0, PROJECTED_COLUMNS).unwrap(),
    );
    let demand = TableViewportDemand::new(
        1,
        1,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![region]).unwrap(),
        (0..PROJECTED_COLUMNS)
            .map(|column| (TableIndex::new(column), column + 10))
            .collect::<Vec<_>>()
            .into(),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(demand).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.planning_projection_visits_for_test() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("projection preprocessing begins");
    let release_worker = source.block_worker_for_test().await.unwrap();
    assert!(
        source.planning_projection_visits_for_test() < PROJECTED_COLUMNS,
        "the worker must return to its mailbox before preprocessing the whole projection"
    );
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tombstone queues while projection preprocessing is paused");
    drop(release_worker);
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn cached_narrow_tile_does_not_retain_the_whole_demand_projection() {
    const PROJECTED_COLUMNS: u64 = 4_096;
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let visible = CellRange::new(
        AxisRange::from_u64(0, 1).unwrap(),
        AxisRange::from_u64(0, 1).unwrap(),
    );
    let predicted = CellRange::new(
        AxisRange::from_u64(0, 1).unwrap(),
        AxisRange::from_u64(0, PROJECTED_COLUMNS).unwrap(),
    );
    let demand = TableViewportDemand::new(
        1,
        1,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![visible]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![visible]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![predicted]).unwrap(),
        (0..PROJECTED_COLUMNS)
            .map(|column| (TableIndex::new(column), column + 10))
            .collect::<Vec<_>>()
            .into(),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(demand).unwrap();
    let pending = start_rx.recv().await.expect("visible narrow tile starts");
    assert_eq!(pending.batch.requests[0].key.columns.len(), 1);
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "narrow",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("narrow tile enters cache");
    assert_eq!(source.cached_projected_columns_for_test(), 1);
    assert_eq!(source.retained_projection_keys_for_test(), 1);
}

#[tokio::test]
async fn visible_preflight_clamps_row_tiles_to_source_row_count() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(exact_demand(0..u64::MAX, 0..1, 1, 1))
        .unwrap();

    let pending = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("out-of-domain rows do not consume visible authorization")
        .expect("the one in-domain row tile starts");
    assert_eq!(
        pending.batch.requests[0].rows,
        AxisRange::from_u64(0, 1).unwrap()
    );
    assert_eq!(source.diagnostics().budget_rejections, 0);
}

#[tokio::test]
async fn zero_row_source_clamps_visible_preflight_to_zero_tiles() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::ZERO,
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(exact_demand(0..u64::MAX, 0..1, 1, 1))
        .unwrap();
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    let metadata = tokio::time::timeout(Duration::from_secs(1), source.worker_metadata_for_test())
        .await
        .expect("zero-row planning completes in bounded turns")
        .unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert_eq!(source.diagnostics().budget_rejections, 0);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn same_coordinate_projection_ties_start_in_stable_lease_order() {
    for iteration in 0..3 {
        let (start_tx, mut start_rx) = mpsc::channel(2);
        let mut config = test_config(1, 1);
        config.max_tiles = 8;
        config.max_in_flight = 1;
        config.max_queued = 8;
        config.max_batch_tiles = 1;
        config.max_work_units_per_turn = 1;
        let source = TiledTableDataSource::<String, u64, u64>::new(
            TableIndex::new(1),
            DataRevisions::default(),
            1,
            RuntimeContext::new(tokio::runtime::Handle::current()),
            Arc::new(ControlledLoader { starts: start_tx }),
            Arc::new(ImmediateClock),
            Arc::new(ZeroJitter),
            config,
        )
        .unwrap();
        let release_worker = source.block_worker_for_test().await.unwrap();
        let leases = (10..18)
            .map(|column_key| {
                let lease = source.open_demand();
                lease
                    .publish(exact_demand_with_key(0..1, 0, column_key, 1, 1))
                    .unwrap();
                lease
            })
            .collect::<Vec<_>>();
        tokio::time::timeout(Duration::from_secs(1), async {
            while source.worker_mailbox_capacity_for_test() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both lease updates are queued before planning");
        drop(release_worker);

        for expected in 10..18 {
            let pending = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
                .await
                .expect("one deterministic projection starts")
                .expect("loader channel remains open");
            assert_eq!(
                pending.batch.requests[0].key.columns[0].1, expected,
                "iteration {iteration} must preserve lease order for every exact sort tie"
            );
            assert!(
                pending
                    .respond
                    .send(Ok(vec![ready_tile(
                        &pending.batch.requests[0],
                        "ordered",
                        1,
                    )]))
                    .is_ok()
            );
        }
        drop(leases);
    }
}

#[tokio::test]
async fn oversized_speculation_is_truncated_without_rejecting_fitting_visible_work() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(predicted_row_demand(0..1, 0..10, 1, 1))
        .unwrap();
    let visible = start_rx.recv().await.expect("fitting visible tile starts");
    assert_eq!(visible.batch.requests[0].priority, DemandPriority::Visible);
    let metadata = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.queued_batches == 1 {
                break metadata;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("fueled scheduling installs the one authorized queued batch");
    assert_eq!(metadata.desired_tiles, 3);
    assert_eq!(metadata.active_batches, 1);
    assert_eq!(metadata.queued_batches, 1);
    assert_eq!(source.diagnostics().budget_rejections, 0);
    assert_eq!(source.budget_error_region_count_for_test(), 0);
}

#[tokio::test]
async fn empty_large_q_planning_debits_every_lease_and_phase_transition() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_queued = 8;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let release_worker = source.block_worker_for_test().await.unwrap();
    let leases = (0..8)
        .map(|offset| {
            let lease = source.open_demand();
            lease.publish(empty_demand(offset + 1, 1)).unwrap();
            lease
        })
        .collect::<Vec<_>>();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all eight latest-value relays are queued");
    drop(release_worker);
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().planning_yields < 50 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("empty lease visits are still split across bounded worker turns");
    assert_eq!(source.diagnostics().planning_yields, 50);
    assert_eq!(
        source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .desired_tiles,
        0
    );
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    drop(leases);
}

#[tokio::test]
async fn repeated_budget_failures_replace_bounded_metadata_and_valid_demand_clears_it() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();

    for epoch in 1..=8 {
        lease.publish(exact_demand(0..2, 0..1, epoch, 1)).unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while source.diagnostics().budget_rejections < epoch {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("each rejected latest demand is handled");
        assert_eq!(source.budget_error_region_count_for_test(), 1);
    }
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));

    lease.publish(exact_demand(0..1, 0..1, 9, 1)).unwrap();
    let pending = start_rx.recv().await.expect("valid replacement starts");
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "valid",
                64
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("valid completion enters the bounded cache");
    assert_eq!(source.budget_error_region_count_for_test(), 0);
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "valid:0:10"
    ));
}

#[tokio::test]
async fn identical_rejected_regions_reuse_the_published_budget_index() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_tiles = 1;
    config.max_work_units_per_turn = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first rejected region publishes its point index");
    let build_steps = source.diagnostics().budget_index_steps;
    assert!(build_steps > 0);

    lease.publish(exact_demand(0..2, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("epoch-only rejected policy still commits its latest desired root");
    assert_eq!(source.diagnostics().budget_index_steps, build_steps);
    assert_eq!(source.budget_error_region_count_for_test(), 1);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn rejected_column_budget_does_not_poison_admitted_sibling_column_or_row_key() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let admitted = source.open_demand();
    admitted.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let ready = start_rx.recv().await.expect("admitted sibling starts");
    assert!(
        ready
            .respond
            .send(Ok(vec![ready_tile(
                &ready.batch.requests[0],
                "admitted",
                1
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "admitted:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first column becomes ready");

    let rejected = source.open_demand();
    rejected.publish(exact_demand(0..2, 1..2, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("second visible column is rejected by the aggregate tile budget");

    let snapshot = source.snapshot();
    assert!(matches!(
        snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "admitted:0:10"
    ));
    assert!(matches!(
        snapshot.cell(TableIndex::ZERO, TableIndex::new(1), &11),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
    assert!(matches!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(1_000)
    ));
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn wide_admitted_loading_beats_overlapping_budget_error_with_logarithmic_lookup_work() {
    const COLUMNS: u64 = 512;
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, COLUMNS as u32);
    config.max_tiles = 1;
    config.max_in_flight = 1;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    config.max_work_units_per_turn = 8;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let release_worker = source.block_worker_for_test().await.unwrap();
    let admitted = source.open_demand();
    let rejected = source.open_demand();
    admitted
        .publish(projected_demand(
            0..1,
            0..COLUMNS,
            1,
            1,
            (0..COLUMNS)
                .map(|column| (TableIndex::new(column), 10_000 + column))
                .collect::<Vec<_>>()
                .into(),
        ))
        .unwrap();
    rejected
        .publish(projected_demand(
            0..1,
            0..COLUMNS,
            1,
            1,
            (0..COLUMNS)
                .map(|column| (TableIndex::new(column), 20_000 + column))
                .collect::<Vec<_>>()
                .into(),
        ))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both projection leases are queued");
    drop(release_worker);
    let _pending = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("the admitted wide tile starts")
        .expect("loader start channel remains open");
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the overlapping second projection is rejected");

    let last_display = TableIndex::new(COLUMNS - 1);
    let admitted_key = 10_000 + COLUMNS - 1;
    let rejected_key = 20_000 + COLUMNS - 1;
    let snapshot = source.snapshot();
    let before = source.lookup_probe_count_for_test();
    assert!(matches!(
        snapshot.cell(TableIndex::ZERO, last_display, &admitted_key),
        TableLoadState::Loading
    ));
    let operations = source.lookup_probe_count_for_test() - before;
    assert!(
        operations <= 16,
        "one 512-column active projection lookup used {operations} internal comparisons"
    );
    assert!(matches!(
        snapshot.cell(TableIndex::ZERO, last_display, &rejected_key),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
}

#[tokio::test]
async fn active_cell_lookup_is_constant_with_many_overlapping_projection_variants() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 64);
    config.max_tiles = 32;
    config.max_in_flight = 1;
    config.max_queued = 32;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let mut leases = Vec::new();
    for variant in 0..32_u64 {
        let lease = source.open_demand();
        lease
            .publish(projected_demand(
                0..1,
                0..64,
                variant + 1,
                1,
                Arc::from([
                    (TableIndex::ZERO, 10),
                    (TableIndex::new(variant + 1), 1_000 + variant),
                ]),
            ))
            .unwrap();
        leases.push(lease);
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.desired_tiles == 32 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all projection variants become active");

    let snapshot = source.snapshot();
    let _ = std::hint::black_box(snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10));
    let before_ops = source.lookup_probe_count_for_test();
    let before_alloc = kui::alloc_counter::AllocSnapshot::current_thread();
    for _ in 0..128 {
        assert!(matches!(
            snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Loading
        ));
    }
    let allocations = kui::alloc_counter::AllocSnapshot::current_thread().delta_since(before_alloc);
    assert_eq!(allocations.allocs, 0);
    assert_eq!(
        source.lookup_probe_count_for_test() - before_ops,
        128 * 3,
        "each frame lookup traverses exactly the active tile, display, and stable-key maps"
    );
    assert_eq!(source.active_cell_bucket_count_for_test(), 33);
    assert_eq!(source.active_claim_count_for_test(), 96);
    drop(leases);
}

#[tokio::test]
async fn concurrent_views_with_different_stable_keys_at_one_display_index_keep_rows_usable() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(1, 1);
    config.max_tiles = 2;
    config.max_in_flight = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let first = source.open_demand();
    let second = source.open_demand();
    first
        .publish(exact_demand_with_key(0..1, 0, 10, 1, 1))
        .unwrap();
    second
        .publish(exact_demand_with_key(0..1, 0, 20, 1, 1))
        .unwrap();
    for label in ["first", "second"] {
        let pending = start_rx.recv().await.expect("one projection starts");
        assert!(
            pending
                .respond
                .send(Ok(vec![ready_tile(&pending.batch.requests[0], label, 1)]))
                .is_ok()
        );
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both exact stable identities enter cache");
    let snapshot = source.snapshot();
    assert!(matches!(
        snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(_)
    ));
    assert!(matches!(
        snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &20),
        TableLoadState::Ready(_)
    ));
    assert!(matches!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(1_000)
    ));
}

#[tokio::test]
async fn overlapping_payloads_resolve_each_row_and_cell_by_its_actual_load_state() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(2, 2);
    config.max_tiles = 2;
    config.max_accounted_bytes = accounted_tile_budget(2, 2, &[64, 64]);
    config.max_in_flight = 2;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(2),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let wide = source.open_demand();
    let narrow = source.open_demand();
    wide.publish(projected_demand(
        0..2,
        0..2,
        1,
        1,
        Arc::from([(TableIndex::ZERO, 10), (TableIndex::new(1), 11)]),
    ))
    .unwrap();
    narrow
        .publish(exact_demand_with_key(0..2, 0, 10, 2, 1))
        .unwrap();

    let mut starts = vec![
        start_rx.recv().await.expect("first projection starts"),
        start_rx.recv().await.expect("second projection starts"),
    ];
    starts.sort_by_key(|pending| pending.batch.requests[0].key.columns.len());
    let narrow_start = starts.remove(0);
    let wide_start = starts.remove(0);
    let narrow_request = &narrow_start.batch.requests[0];
    let wide_request = &wide_start.batch.requests[0];
    let narrow_loaded = LoadedTile {
        key: narrow_request.key.clone(),
        attempt_generation: narrow_request.attempt_generation,
        rows: narrow_request.rows,
        row_keys: Arc::from([TableLoadState::Stale(1_000), TableLoadState::Ready(1_001)]),
        columns: Arc::from([10]),
        cells: Arc::from([
            TableLoadState::Stale("narrow-stale".to_owned()),
            TableLoadState::Ready("narrow-ready".to_owned()),
        ]),
        declared_payload_bytes: 64,
    };
    let wide_loaded = LoadedTile {
        key: wide_request.key.clone(),
        attempt_generation: wide_request.attempt_generation,
        rows: wide_request.rows,
        row_keys: Arc::from([TableLoadState::Ready(1_000), TableLoadState::Stale(1_001)]),
        columns: Arc::from([10, 11]),
        cells: Arc::from([
            TableLoadState::Ready("wide-ready".to_owned()),
            TableLoadState::Ready("wide-other-0".to_owned()),
            TableLoadState::Stale("wide-stale".to_owned()),
            TableLoadState::Ready("wide-other-1".to_owned()),
        ]),
        declared_payload_bytes: 64,
    };
    assert!(narrow_start.respond.send(Ok(vec![narrow_loaded])).is_ok());
    assert!(wide_start.respond.send(Ok(vec![wide_loaded])).is_ok());

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let snapshot = source.snapshot();
            if matches!(
                snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "wide-ready"
            ) && matches!(
                snapshot.cell(TableIndex::new(1), TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "narrow-ready"
            ) && matches!(
                snapshot.row_key(TableIndex::ZERO),
                TableLoadState::Ready(1_000)
            ) && matches!(
                snapshot.row_key(TableIndex::new(1)),
                TableLoadState::Ready(1_001)
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual per-value Ready states win complementary Stale contributors");
}

#[tokio::test]
async fn settled_payload_errors_surface_until_an_overlapping_projection_is_loading() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 2);
    config.max_tiles = 2;
    config.max_accounted_bytes = accounted_tile_budget(1, 2, &[64, 64]);
    config.max_in_flight = 2;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();

    let narrow = source.open_demand();
    narrow
        .publish(exact_demand_with_key(0..1, 0, 10, 1, 1))
        .unwrap();
    let narrow_start = start_rx.recv().await.expect("narrow projection starts");
    let narrow_request = &narrow_start.batch.requests[0];
    assert!(
        narrow_start
            .respond
            .send(Ok(vec![LoadedTile {
                key: narrow_request.key.clone(),
                attempt_generation: narrow_request.attempt_generation,
                rows: narrow_request.rows,
                row_keys: Arc::from([TableLoadState::Error(TableDataError::new(
                    kui_table::TableErrorKind::Permanent,
                    "payload row error",
                ))]),
                columns: Arc::from([10]),
                cells: Arc::from([TableLoadState::Error(TableDataError::new(
                    kui_table::TableErrorKind::Permanent,
                    "payload cell error",
                ))]),
                declared_payload_bytes: 64,
            }]))
            .is_ok()
    );

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let snapshot = source.snapshot();
            let row_error = matches!(
                snapshot.row_key(TableIndex::ZERO),
                TableLoadState::Error(ref error) if error.message.as_ref() == "payload row error"
            );
            let cell_error = matches!(
                snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Error(ref error) if error.message.as_ref() == "payload cell error"
            );
            if row_error && cell_error {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a settled payload exposes its exact row and cell error states");

    let wide = source.open_demand();
    wide.publish(projected_demand(
        0..1,
        0..2,
        1,
        1,
        Arc::from([(TableIndex::ZERO, 10), (TableIndex::new(1), 11)]),
    ))
    .unwrap();
    let _wide_start = start_rx.recv().await.expect("wide projection starts");

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let snapshot = source.snapshot();
            if matches!(snapshot.row_key(TableIndex::ZERO), TableLoadState::Loading)
                && matches!(
                    snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                    TableLoadState::Loading
                )
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("an overlapping loading projection takes priority over a settled sibling");
}

#[tokio::test]
async fn overlapping_loader_errors_choose_exact_attempt_order_and_promote_on_removal() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 2);
    config.max_tiles = 2;
    config.max_in_flight = 2;
    config.max_queued = 2;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let wide = source.open_demand();
    let narrow = source.open_demand();
    wide.publish(projected_demand(
        0..1,
        0..2,
        1,
        1,
        Arc::from([(TableIndex::ZERO, 10), (TableIndex::new(1), 11)]),
    ))
    .unwrap();
    narrow
        .publish(exact_demand_with_key(0..1, 0, 10, 1, 1))
        .unwrap();
    let mut starts = vec![
        start_rx.recv().await.expect("first projection starts"),
        start_rx.recv().await.expect("second projection starts"),
    ];
    starts.sort_by_key(|pending| pending.batch.requests[0].attempt_generation);
    let lower = starts.remove(0);
    let higher = starts.remove(0);
    let lower_is_narrow = lower.batch.requests[0].key.columns.len() == 1;
    assert!(
        higher
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "higher attempt error",
            )))
            .is_ok()
    );
    assert!(
        lower
            .respond
            .send(Err(TableDataError::new(
                kui_table::TableErrorKind::Permanent,
                "lower attempt error",
            )))
            .is_ok()
    );

    let lower_result = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let snapshot = source.snapshot();
            let row_is_lower = matches!(
                snapshot.row_key(TableIndex::ZERO),
                TableLoadState::Error(ref error) if error.message.as_ref() == "lower attempt error"
            );
            let cell_is_lower = matches!(
                snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Error(ref error) if error.message.as_ref() == "lower attempt error"
            );
            if row_is_lower && cell_is_lower {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    if let Err(error) = lower_result {
        let snapshot = source.snapshot();
        let metadata = source.worker_metadata_for_test().await.unwrap();
        panic!(
            "exact lower attempt wins independent of completion order: {error:?}; row={:?}; cell={:?}; revisions={:?}; errors={}; metadata={metadata:?}",
            snapshot.row_key(TableIndex::ZERO),
            snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            snapshot.revisions(),
            source.transient_error_entry_count_for_test(),
        )
    }

    if lower_is_narrow {
        narrow.suspend().unwrap();
    } else {
        wide.suspend().unwrap();
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let snapshot = source.snapshot();
            let row_is_higher = matches!(
                snapshot.row_key(TableIndex::ZERO),
                TableLoadState::Error(ref error) if error.message.as_ref() == "higher attempt error"
            );
            let cell_is_higher = matches!(
                snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Error(ref error) if error.message.as_ref() == "higher attempt error"
            );
            if row_is_higher && cell_is_higher {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("removing the winning exact claim promotes the next ordered error");
}

#[tokio::test]
async fn stale_while_revalidate_never_returns_loading_flicker() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let initial = start_rx.recv().await.expect("initial request starts");
    assert!(
        initial
            .respond
            .send(Ok(vec![ready_tile(&initial.batch.requests[0], "old", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "old:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("initial tile becomes ready");

    assert!(matches!(
        source.refresh(IntentToken::new(99).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.snapshot().demand_generation() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refresh advances the data generation");
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "old:0:10"
    ));
    assert!(matches!(
        source.snapshot().row_key(TableIndex::ZERO),
        TableLoadState::Stale(1_000)
    ));
    lease.publish(exact_demand(0..2, 0..1, 2, 2)).unwrap();
    let refresh = start_rx.recv().await.expect("refresh request starts");

    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "old:0:10"
    ));
    assert_eq!(
        source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .stale_origin_pins,
        1
    );
    assert_eq!(source.diagnostics().stale_hits, 1);
    assert!(
        refresh
            .respond
            .send(Ok(vec![ready_tile(&refresh.batch.requests[0], "new", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "new:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refreshed tile replaces stale data");
}

async fn refreshed_stale_fixture(
    generation_two_demand: TableViewportDemand<u64>,
) -> (
    IntegrationTiledSource,
    TableDemandLease<u64>,
    mpsc::Receiver<PendingBatch>,
) {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    config.max_accounted_bytes = accounted_tile_bytes(2, 1, 64);
    config.max_in_flight = 2;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let initial = start_rx.recv().await.expect("initial visible tile starts");
    assert!(
        initial
            .respond
            .send(Ok(vec![ready_tile(&initial.batch.requests[0], "old", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "old:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("initial visible tile enters cache");

    assert!(matches!(
        source.refresh(IntentToken::new(111).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.snapshot().demand_generation() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refresh advances generation");
    lease.publish(generation_two_demand).unwrap();
    (source, lease, start_rx)
}

async fn assert_higher_priority_displaces_stale(
    source: &IntegrationTiledSource,
    lease: &TableDemandLease<u64>,
    start_rx: &mut mpsc::Receiver<PendingBatch>,
) {
    assert!(matches!(
        source.refresh(IntentToken::new(112).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.snapshot().demand_generation() != 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("second refresh advances generation");
    lease
        .publish(predicted_row_demand(2..4, 0..4, 3, 3))
        .unwrap();
    let mut starts = vec![
        start_rx
            .recv()
            .await
            .expect("higher-priority visible starts"),
        start_rx
            .recv()
            .await
            .expect("lower-priority refresh starts"),
    ];
    starts.sort_by_key(|pending| match pending.batch.requests[0].priority {
        DemandPriority::Visible => 0,
        DemandPriority::Overscan => 1,
        DemandPriority::Predicted => 2,
    });
    let higher_priority = starts.remove(0);
    let displaced_refresh = starts.remove(0);
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "refreshed:0:10"
    ));
    assert!(
        higher_priority
            .respond
            .send(Ok(vec![ready_tile(
                &higher_priority.batch.requests[0],
                "higher-priority",
                64,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "higher-priority:2:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("higher-priority tile displaces the predicted stale origin");
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Loading
    ));
    assert_eq!(
        source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .stale_origin_pins,
        0
    );
    assert_eq!(source.diagnostics().evictions, 2);
    assert!(
        source.snapshot_retained_declared_payload_bytes_for_test()
            <= source.diagnostics().current_accounted_bytes
    );
    drop(displaced_refresh);
}

#[tokio::test]
async fn visible_stale_origin_survives_predicted_completion_pressure() {
    let (source, lease, mut start_rx) =
        refreshed_stale_fixture(predicted_row_demand(0..2, 0..4, 2, 2)).await;
    let mut starts = vec![
        start_rx.recv().await.expect("visible refresh starts"),
        start_rx.recv().await.expect("predicted request starts"),
    ];
    starts.sort_by_key(|pending| match pending.batch.requests[0].priority {
        DemandPriority::Visible => 0,
        DemandPriority::Overscan => 1,
        DemandPriority::Predicted => 2,
    });
    let visible = starts.remove(0);
    let predicted = starts.remove(0);
    assert_eq!(visible.batch.requests[0].priority, DemandPriority::Visible);
    assert_eq!(
        predicted.batch.requests[0].priority,
        DemandPriority::Predicted
    );
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "old:0:10"
    ));

    assert!(
        predicted
            .respond
            .send(Ok(vec![ready_tile(
                &predicted.batch.requests[0],
                "predicted",
                64,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().in_flight != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("predicted completion settles while visible refresh remains in flight");

    assert_eq!(source.diagnostics().evictions, 0);
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "old:0:10"
    ));
    assert!(matches!(
        source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
    assert!(
        source.snapshot_retained_declared_payload_bytes_for_test()
            <= source.diagnostics().current_accounted_bytes
    );
    assert_eq!(
        source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .stale_origin_pins,
        1
    );

    assert!(
        visible
            .respond
            .send(Ok(vec![ready_tile(
                &visible.batch.requests[0],
                "refreshed",
                64,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "refreshed:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("same-identity refresh replaces its visible stale origin");
    assert_eq!(
        source
            .worker_metadata_for_test()
            .await
            .unwrap()
            .stale_origin_pins,
        0
    );
    assert!(
        source.snapshot_retained_declared_payload_bytes_for_test()
            <= source.diagnostics().current_accounted_bytes
    );

    assert_higher_priority_displaces_stale(&source, &lease, &mut start_rx).await;
}

#[tokio::test]
async fn stale_reuse_lookup_is_indexed_independent_of_cached_tile_count() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(1, 1);
    config.max_tiles = 32;
    config.max_batch_tiles = 32;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..32, 0..1, 1, 1)).unwrap();
    let initial = start_rx.recv().await.expect("one adjacent initial batch");
    assert_eq!(initial.batch.requests.len(), 32);
    let loaded = initial
        .batch
        .requests
        .iter()
        .map(|request| ready_tile(request, "cached", 1))
        .collect();
    assert!(initial.respond.send(Ok(loaded)).is_ok());
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 32 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all bounded cache entries publish");
    assert!(
        source.stale_reuse_index_origins_for_test() <= source.diagnostics().current_tiles,
        "reuse origin metadata is bounded by cached entries"
    );

    assert!(matches!(
        source.refresh(IntentToken::new(100).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.snapshot().demand_generation() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refresh advances generation");
    let before = source.stale_reuse_probe_count_for_test();
    lease.publish(exact_demand(31..32, 0..1, 2, 2)).unwrap();
    let _refresh = start_rx.recv().await.expect("one indexed refresh starts");

    assert!(matches!(
        source.snapshot().cell(TableIndex::new(31), TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "cached:31:10"
    ));
    assert_eq!(source.stale_reuse_probe_count_for_test() - before, 1);
    assert!(source.stale_reuse_index_origins_for_test() <= 32);
}

#[tokio::test]
async fn u64_max_2d_visible_demand_is_rejected_without_expansion_or_io() {
    let (request_tx, mut request_rx) = mpsc::channel(1);
    let config = test_config(1, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(u64::MAX),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(RecordingLoader {
            requests: request_tx,
        }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let region = CellRange::new(
        AxisRange::from_u64(0, u64::MAX).unwrap(),
        AxisRange::from_u64(0, u64::MAX).unwrap(),
    );
    let demand = TableViewportDemand::new(
        1,
        1,
        TableDemandWindow::new(DemandPriority::Visible, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Overscan, smallvec![region]).unwrap(),
        TableDemandWindow::new(DemandPriority::Predicted, smallvec![region]).unwrap(),
        Arc::from([(TableIndex::ZERO, 10)]),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(demand).unwrap();

    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("checked u128 preflight rejects without expanding logical demand");
    assert!(matches!(
        request_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().desired_tiles, 0);
    assert_eq!(source.diagnostics().planning_yields, 0);
    assert_eq!(source.budget_error_region_count_for_test(), 1);
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert_eq!(metadata.latest_attempts, 0);
    assert_eq!(metadata.active_batches, 0);
    assert_eq!(metadata.queued_tiles, 0);
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::new(u64::MAX - 1), TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::BudgetExceeded
    ));
}

#[tokio::test]
async fn diagonal_prefetch_requests_only_intersecting_tiles() {
    let (request_tx, mut request_rx) = mpsc::channel(4);
    let config = test_config(4, 4);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(RecordingLoader {
            requests: request_tx,
        }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(diagonal_demand(1, 1)).unwrap();

    let first = request_rx.recv().await.expect("first diagonal tile starts");
    let second = request_rx
        .recv()
        .await
        .expect("second diagonal tile starts");
    let mut coordinates = first
        .requests
        .iter()
        .chain(second.requests.iter())
        .map(|request| request.key.coordinate)
        .collect::<Vec<_>>();
    coordinates.sort_by_key(|coordinate| (coordinate.row_tile, coordinate.column_tile));
    assert_eq!(
        coordinates,
        [TileCoordinate::new(0, 0), TileCoordinate::new(1, 1)]
    );
    assert_eq!(source.diagnostics().tiles_requested, 2);
}

#[tokio::test]
async fn saturated_mailbox_coalesces_to_latest_without_blocking_publisher() {
    let (request_tx, _request_rx) = mpsc::channel(4);
    let mut config = test_config(1, 1);
    config.max_queued = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1_000),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(RecordingLoader {
            requests: request_tx,
        }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().desired_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("initial demand reaches the worker");

    let release_worker = source.block_worker_for_test().await.unwrap();
    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(101).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
            columns: ChangedColumns::Keys(smallvec![10]),
        }),
        IntentReceipt::Accepted { .. }
    ));
    lease.publish(exact_demand(0..1, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.blocked_relay_reserve_count_for_test() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("relay deterministically reaches the saturated mailbox");
    for epoch in 3..=100 {
        lease.publish(exact_demand(0..1, 0..1, epoch, 1)).unwrap();
    }
    assert!(release_worker.send(()).is_ok());

    let settled = tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().mailbox_coalesces == 0 || source.diagnostics().desired_tiles != 1
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        settled.is_ok(),
        "bounded relay forwards only its latest blocked value: {:?}",
        source.diagnostics()
    );
    assert_eq!(source.active_demand_relays_for_test(), 1);
    assert_eq!(source.diagnostics().desired_tiles, 1);
    assert!(source.diagnostics().mailbox_coalesces >= 1);
}

#[tokio::test]
async fn publications_ordered_after_the_relayed_epoch_never_coalesce() {
    let (request_tx, _request_rx) = mpsc::channel(4);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(1_000),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(RecordingLoader {
            requests: request_tx,
        }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    assert_eq!(source.relayed_demand_epoch_for_test(), 0);
    let lease = source.open_demand();
    for epoch in 1..=32 {
        lease.publish(exact_demand(0..1, 0..1, epoch, 1)).unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while source.relayed_demand_epoch_for_test() != epoch {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("relay forwards each published epoch");
    }
    assert_eq!(source.diagnostics().mailbox_coalesces, 0);
}

#[tokio::test]
async fn overlapping_live_leases_deduplicate_one_exact_request() {
    let (request_tx, mut request_rx) = mpsc::channel(2);
    let config = test_config(2, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(RecordingLoader {
            requests: request_tx,
        }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let first = source.open_demand();
    let second = source.open_demand();
    first.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let initial = request_rx
        .recv()
        .await
        .expect("first lease starts one tile");
    assert_eq!(initial.requests.len(), 1);
    second.publish(exact_demand(0..2, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().deduplicated_requests == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("overlapping live lease is reconciled");

    assert!(matches!(
        request_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().desired_tiles, 1);
    assert_eq!(source.diagnostics().request_starts, 1);
}

#[tokio::test]
async fn loader_batches_never_exceed_max_in_flight() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let mut config = test_config(1, 1);
    config.max_in_flight = 2;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..4, 0..1, 1, 1)).unwrap();
    let first = start_rx.recv().await.expect("first permit starts");
    let _second = start_rx.recv().await.expect("second permit starts");
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.diagnostics().in_flight, 2);
    assert_eq!(source.diagnostics().in_flight_high_water, 2);

    assert!(
        first
            .respond
            .send(Ok(vec![ready_tile(&first.batch.requests[0], "first", 1)]))
            .is_ok()
    );
    let _third = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("released permit starts queued batch")
        .expect("third batch exists");
    assert!(source.diagnostics().in_flight <= 2);
    assert_eq!(source.diagnostics().in_flight_high_water, 2);
}

#[tokio::test]
async fn saturated_completion_keeps_permit_until_worker_accounts_old_batch() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(1, 1);
    config.max_tiles = 2;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let first = start_rx.recv().await.expect("first batch owns the permit");
    let release_worker = source.block_worker_for_test().await.unwrap();

    lease.publish(exact_demand(1..2, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.worker_mailbox_capacity_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement demand saturates the worker mailbox");
    assert!(
        first
            .respond
            .send(Ok(vec![ready_tile(&first.batch.requests[0], "first", 1)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.completion_send_waiters_for_test() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("completion waits behind the saturated demand command");

    release_worker.send(()).unwrap();
    let second = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
        .await
        .expect("replacement starts after old completion is accounted")
        .expect("replacement loader remains connected");
    assert_eq!(
        second.batch.requests[0].key.coordinate,
        TileCoordinate::new(1, 0)
    );
    assert_eq!(source.diagnostics().in_flight, 1);
    assert_eq!(source.diagnostics().in_flight_high_water, 1);
}

#[tokio::test]
async fn authorized_visible_work_deferred_by_queue_eventually_starts() {
    let (start_tx, mut start_rx) = mpsc::channel(5);
    let mut config = test_config(1, 1);
    config.max_tiles = 4;
    config.max_in_flight = 1;
    config.max_queued = 1;
    config.max_batch_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..4, 0..1, 1, 1)).unwrap();

    for expected_row in 0..4 {
        let pending = tokio::time::timeout(Duration::from_secs(1), start_rx.recv())
            .await
            .expect("authorized deferred work must eventually start")
            .expect("one deferred batch remains");
        assert_eq!(pending.batch.requests[0].rows.start().get(), expected_row);
        assert!(
            pending
                .respond
                .send(Ok(vec![ready_tile(
                    &pending.batch.requests[0],
                    "deferred",
                    1,
                )]))
                .is_ok()
        );
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 4 || source.diagnostics().in_flight != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all authorized work completes within hard bounds");
    assert_eq!(source.diagnostics().in_flight_high_water, 1);
    assert_eq!(source.diagnostics().queued_high_water, 1);
    assert_eq!(source.diagnostics().budget_rejections, 0);
}

#[tokio::test]
async fn loader_result_order_is_independent_from_request_order() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("adjacent batch starts");
    let mut returned = pending
        .batch
        .requests
        .iter()
        .map(|request| ready_tile(request, "unordered", 1))
        .collect::<Vec<_>>();
    returned.reverse();
    assert!(pending.respond.send(Ok(returned)).is_ok());
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("arbitrary loader result order validates atomically");
    for row in 0..2 {
        assert!(matches!(
            source.snapshot().cell(TableIndex::new(row), TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == &format!("unordered:{row}:10")
        ));
    }
}

#[tokio::test]
async fn conflicting_row_keys_within_one_batch_reject_every_member() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..2, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("two column tiles coalesce");
    assert_eq!(pending.batch.requests.len(), 2);
    let first = ready_tile(&pending.batch.requests[0], "first", 1);
    let mut conflicting = ready_tile(&pending.batch.requests[1], "second", 1);
    conflicting.row_keys = Arc::from([TableLoadState::Ready(9_000), TableLoadState::Ready(9_001)]);
    assert!(pending.respond.send(Ok(vec![first, conflicting])).is_ok());
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("same-batch row conflict publishes one atomic error");
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::new(1), &11),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::InvalidSource
    ));
    assert_eq!(source.diagnostics().current_tiles, 0);
}

#[tokio::test]
async fn conflicting_row_keys_against_existing_canonical_reject_new_projection() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let config = test_config(2, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let initial = start_rx.recv().await.expect("canonical projection starts");
    assert!(
        initial
            .respond
            .send(Ok(vec![ready_tile(
                &initial.batch.requests[0],
                "canonical",
                1
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("canonical rows enter cache");

    lease.publish(exact_demand(0..2, 1..2, 2, 1)).unwrap();
    let next = start_rx.recv().await.expect("second projection starts");
    let mut conflicting = ready_tile(&next.batch.requests[0], "conflict", 1);
    conflicting.row_keys = Arc::from([TableLoadState::Ready(7_000), TableLoadState::Ready(7_001)]);
    assert!(next.respond.send(Ok(vec![conflicting])).is_ok());
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::new(1), &11),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("existing canonical conflict is rejected");
    assert_eq!(source.diagnostics().current_tiles, 1);
    let starts = source.diagnostics().request_starts;
    lease.publish(exact_demand(0..2, 0..1, 3, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "canonical:0:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("existing canonical tile remains reusable after conflict");
    assert_eq!(source.diagnostics().request_starts, starts);
}

#[tokio::test]
async fn suspended_demand_cancels_speculation_and_remains_reusable() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let config = test_config(2, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            10..12,
            1,
            1,
        ))
        .unwrap();
    let speculative = start_rx.recv().await.expect("speculative request starts");

    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), speculative.cancellation.cancelled())
        .await
        .expect("suspension cancels obsolete speculative request");
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().desired_tiles != 0 || source.diagnostics().pinned_tiles != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("suspension removes desired and pin metadata");

    lease.publish(exact_demand(0..2, 0..1, 2, 1)).unwrap();
    let resumed = start_rx
        .recv()
        .await
        .expect("reused lease starts new request");
    assert_eq!(
        resumed.batch.requests[0].key.coordinate,
        TileCoordinate::new(0, 0)
    );
    assert_eq!(source.active_demand_relays_for_test(), 1);
    assert_eq!(source.diagnostics().desired_tiles, 1);
}

#[tokio::test]
async fn app_runtime_shutdown_cancels_worker_relay_and_loader_tasks() {
    let runtime = RuntimeContext::new(tokio::runtime::Handle::current());
    let task_group = runtime.task_group();
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let config = test_config(2, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        runtime,
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let pending = start_rx
        .recv()
        .await
        .expect("loader starts before shutdown");

    let report = task_group.shutdown(Duration::from_secs(1)).await;
    assert!(pending.cancellation.is_cancelled());
    assert!(task_group.is_empty());
    assert_eq!(report.failure_count(), 0, "{report:?}");
    assert!(
        lease.publish(exact_demand(0..2, 0..1, 2, 1)).is_err(),
        "runtime shutdown closes the retained lease when its relay exits"
    );
    drop((lease, source));
}

#[tokio::test]
async fn attempt_id_range_exhaustion_rejects_whole_batch_without_partial_start() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_batch_tiles = 2;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    source
        .set_next_attempt_for_test(Some(u64::MAX))
        .await
        .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();

    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("attempt range exhaustion publishes a typed terminal error");
    assert!(matches!(
        source.snapshot().cell(TableIndex::new(1), TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::InvalidSource
    ));
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty | mpsc::error::TryRecvError::Disconnected)
    ));
    assert_eq!(source.diagnostics().request_starts, 0);
    assert_eq!(source.diagnostics().in_flight, 0);
    assert_eq!(source.diagnostics().terminal_failures, 1);
    assert_eq!(source.diagnostics().budget_rejections, 0);

    assert!(lease.publish(exact_demand(2..3, 0..1, 2, 1)).is_err());
    assert!(matches!(
        source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
        TableLoadState::Error(ref error)
            if error.kind == kui_table::TableErrorKind::InvalidSource
    ));
    assert_eq!(source.diagnostics().request_starts, 0);
}

#[tokio::test]
async fn exhausted_initial_publication_and_generation_counters_are_rejected() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let build = |revisions, generation| {
        TiledTableDataSource::<String, u64, u64>::new(
            TableIndex::new(1),
            revisions,
            generation,
            RuntimeContext::new(tokio::runtime::Handle::current()),
            Arc::new(ControlledLoader {
                starts: start_tx.clone(),
            }),
            Arc::new(ImmediateClock),
            Arc::new(ZeroJitter),
            test_config(1, 1),
        )
    };
    assert!(
        build(
            DataRevisions {
                content: u64::MAX,
                ..DataRevisions::default()
            },
            1
        )
        .is_err()
    );
    assert!(build(DataRevisions::default(), u64::MAX).is_err());
}

#[tokio::test]
async fn completion_at_last_publication_revision_fails_closed_with_typed_terminal_state() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        DataRevisions {
            content: u64::MAX - 1,
            ..DataRevisions::default()
        },
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("last-revision request starts");
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "too-late",
                1
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("publication exhaustion becomes a typed terminal snapshot");
    assert_eq!(source.snapshot().revisions().content, u64::MAX);
    assert_eq!(source.diagnostics().current_tiles, 0);
    assert_eq!(source.diagnostics().terminal_failures, 1);
    assert_eq!(source.diagnostics().budget_rejections, 0);
}

#[tokio::test]
async fn projection_and_budget_clear_exhaustion_fail_closed() {
    let revisions = |content| DataRevisions {
        content,
        ..DataRevisions::default()
    };

    let (projection_tx, mut projection_rx) = mpsc::channel(1);
    let projection = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        revisions(u64::MAX - 2),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader {
            starts: projection_tx,
        }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    let projection_lease = projection.open_demand();
    projection_lease
        .publish(exact_demand(0..1, 0..1, 1, 1))
        .unwrap();
    let pending = projection_rx.recv().await.unwrap();
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(&pending.batch.requests[0], "ready", 1)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while projection.snapshot().revisions().content != u64::MAX - 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    projection_lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            projection
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("projection removal reserves the terminal publication");

    let (budget_tx, _budget_rx) = mpsc::channel(1);
    let mut budget_config = test_config(1, 1);
    budget_config.max_tiles = 1;
    let budget = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        revisions(u64::MAX - 2),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: budget_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        budget_config,
    )
    .unwrap();
    let budget_lease = budget.open_demand();
    budget_lease
        .publish(exact_demand(0..2, 0..1, 1, 1))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            budget
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::BudgetExceeded
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("budget publication consumes the penultimate revision");
    budget_lease
        .publish(exact_demand(0..1, 0..1, 2, 1))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            budget
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("budget clear reserves the terminal publication");
}

#[tokio::test]
async fn refresh_at_last_content_revision_fails_closed() {
    let (refresh_tx, _refresh_rx) = mpsc::channel(1);
    let refresh = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        DataRevisions {
            content: u64::MAX - 1,
            ..DataRevisions::default()
        },
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: refresh_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    assert!(matches!(
        refresh.refresh(IntentToken::new(412).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            refresh
                .snapshot()
                .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::InvalidSource
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refresh reserves the terminal publication");
    assert_eq!(refresh.snapshot().demand_generation(), 1);
}

#[tokio::test]
async fn generation_max_is_reserved_terminal_and_followup_refresh_is_rejected() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        DataRevisions::default(),
        u64::MAX - 1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    let retained_lease = source.open_demand();
    let receipt = source.refresh(IntentToken::new(431).unwrap());
    assert!(matches!(receipt, IntentReceipt::Accepted { .. }));
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().terminal_failures == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the reserved generation sentinel publishes terminal state");
    let state = tokio::time::timeout(
        Duration::from_secs(1),
        receipt.completion().expect("accepted").settled(),
    )
    .await
    .expect("the exhausted refresh settles");
    assert!(matches!(
        state,
        IntentState::Rejected { error } if error.kind == kui_table::TableErrorKind::InvalidSource
    ));
    assert_eq!(source.snapshot().demand_generation(), u64::MAX - 1);
    assert_eq!(source.diagnostics().terminal_failures, 1);
    assert_eq!(source.diagnostics().budget_rejections, 0);
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.active_demand_relays_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("terminalization closes existing demand relays");
    assert!(
        retained_lease
            .publish(exact_demand(0..1, 0..1, 1, u64::MAX - 1))
            .is_err()
    );
    assert!(matches!(
        source.refresh(IntentToken::new(432).unwrap()),
        IntentReceipt::Rejected { error, .. }
            if error.kind == kui_table::TableErrorKind::InvalidSource
    ));
}

#[tokio::test]
async fn refresh_completion_commits_once_the_reset_publishes() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(10),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    // The listener reads the refresh's completion when the reset reaches it.
    // The worker runs only when this test awaits, after the slot is filled.
    let in_flight = Arc::new(OnceLock::<IntentCompletion>::new());
    let state_at_reset = Arc::new(Mutex::new(None));
    let (listener_in_flight, listener_state) =
        (Arc::clone(&in_flight), Arc::clone(&state_at_reset));
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            if let TableChangeSet::Data(data) = change
                && data.kind == DataChangeKind::Reset
                && let Some(completion) = listener_in_flight.get()
            {
                *listener_state.lock().unwrap() = Some(completion.state());
            }
        }))
        .unwrap()
        .subscription;
    let receipt = source.refresh(IntentToken::new(432).unwrap());
    let completion = receipt
        .completion()
        .expect("the tiled source accepts a refresh")
        .clone();
    assert!(in_flight.set(completion.clone()).is_ok());
    let state = tokio::time::timeout(Duration::from_secs(1), completion.settled())
        .await
        .expect("the refresh settles");
    assert_eq!(state, IntentState::Committed);
    // The reset was delivered while the refresh was still pending: it
    // commits only after its reset publishes.
    assert_eq!(*state_at_reset.lock().unwrap(), Some(IntentState::Pending));
    assert_eq!(source.snapshot().demand_generation(), 2);
}

#[tokio::test]
async fn suspending_retried_speculation_cancels_every_attempt_without_error_resurrection() {
    let (start_tx, mut start_rx) = mpsc::channel(4);
    let config = test_config(2, 1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            10..12,
            1,
            1,
        ))
        .unwrap();
    let first = start_rx.recv().await.expect("first speculative attempt");
    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(201).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(10, 12).unwrap()],
            columns: ChangedColumns::Keys(smallvec![10]),
        }),
        IntentReceipt::Accepted { .. }
    ));
    let second = start_rx
        .recv()
        .await
        .expect("manual retry starts concurrently");
    assert_ne!(
        first.batch.requests[0].attempt_generation,
        second.batch.requests[0].attempt_generation
    );

    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(
            first.cancellation.cancelled(),
            second.cancellation.cancelled()
        );
    })
    .await
    .expect("suspension cancels every active speculative batch");
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.desired_tiles == 0
                && metadata.latest_attempts == 0
                && metadata.active_batches == 0
                && metadata.retry_counts == 0
                && metadata.scheduled_retries == 0
                && source.diagnostics().in_flight == 0
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("attempt and cancellation metadata drains after obsolete completions");
    assert_eq!(source.transient_error_entry_count_for_test(), 0);
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::new(10), TableIndex::ZERO, &10),
        TableLoadState::Loading
    ));

    lease.publish(exact_demand(10..12, 0..1, 2, 1)).unwrap();
    let resumed = start_rx
        .recv()
        .await
        .expect("same reusable lease starts again");
    assert!(
        resumed
            .respond
            .send(Ok(vec![ready_tile(
                &resumed.batch.requests[0],
                "resumed",
                1
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::new(10), TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == "resumed:10:10"
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("released historical attempts do not poison later readiness");
}

#[tokio::test]
async fn suspending_demand_cancels_and_drops_its_scheduled_retry_timer() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let (delay_tx, mut delay_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_retries = 2;
    config.initial_backoff = Duration::from_secs(1);
    config.max_backoff = Duration::from_secs(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(CancelAwareClock { delays: delay_tx }),
        Arc::new(OneJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease
        .publish(single_priority_demand(
            DemandPriority::Predicted,
            10..12,
            1,
            1,
        ))
        .unwrap();
    let pending = start_rx.recv().await.expect("retryable attempt starts");
    assert!(
        pending
            .respond
            .send(Err(TableDataError::retryable("schedule then suspend")))
            .is_ok()
    );
    let mut delay = delay_rx.recv().await.expect("one retry timer is retained");
    assert_eq!(delay.duration, Duration::from_secs(1));
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.scheduled_retries, 1);
    assert_eq!(metadata.scheduled_retry_deadlines, 1);
    assert_eq!(metadata.live_retry_waits, 1);

    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), &mut delay.dropped)
        .await
        .expect("suspension drops the pending delay future")
        .expect("drop notice sender remains live until cancellation");
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.desired_tiles, 0);
    assert_eq!(metadata.retry_counts, 0);
    assert_eq!(metadata.scheduled_retries, 0);
    assert_eq!(metadata.scheduled_retry_deadlines, 0);
    assert_eq!(metadata.live_retry_waits, 0);
    assert!(delay.release.send(()).is_err());
}

#[tokio::test]
async fn distinct_retry_keys_share_one_exact_deadline_wait() {
    let (start_tx, mut start_rx) = mpsc::channel(8);
    let (delay_tx, mut delay_rx) = mpsc::channel(8);
    let now = Arc::new(Mutex::new(test_clock_now()));
    let mut config = test_config(1, 1);
    config.max_tiles = 4;
    config.max_in_flight = 4;
    config.max_queued = 4;
    config.max_batch_tiles = 1;
    config.max_retries = 1;
    config.initial_backoff = Duration::from_secs(10);
    config.max_backoff = Duration::from_secs(10);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(FrozenClock {
            now: Arc::clone(&now),
            delays: delay_tx,
        }),
        Arc::new(OneJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..4, 0..1, 1, 1)).unwrap();
    for _ in 0..4 {
        let pending = start_rx.recv().await.expect("distinct attempt starts");
        assert!(
            pending
                .respond
                .send(Err(TableDataError::retryable("shared deadline set")))
                .is_ok()
        );
    }
    let sole_wait = delay_rx.recv().await.expect("earliest retry arms one wait");
    assert_eq!(sole_wait.duration, Duration::from_secs(10));
    let metadata = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.scheduled_retries == 4 {
                break metadata;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all retry keys enter the exact deadline set");
    assert_eq!(metadata.scheduled_retry_deadlines, 4);
    assert_eq!(metadata.live_retry_waits, 1);
    assert!(matches!(
        delay_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    *now.lock().expect("frozen clock mutex is not poisoned") += Duration::from_secs(10);
    assert!(sole_wait.release.send(()).is_ok());
    for _ in 0..4 {
        start_rx
            .recv()
            .await
            .expect("one due retry starts per worker turn");
    }
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.scheduled_retries, 0);
    assert_eq!(metadata.scheduled_retry_deadlines, 0);
    assert_eq!(metadata.live_retry_waits, 0);
    assert!(matches!(
        delay_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn oversize_refresh_replacement_preserves_existing_stale_tile() {
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    config.max_accounted_bytes = accounted_tile_bytes(2, 1, 64);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let initial = start_rx.recv().await.expect("initial tile starts");
    assert!(
        initial
            .respond
            .send(Ok(vec![ready_tile(&initial.batch.requests[0], "old", 64)]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("initial tile enters exact cache budget");

    assert!(matches!(
        source.refresh(IntentToken::new(301).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.snapshot().demand_generation() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refresh advances generation");
    lease.publish(exact_demand(0..2, 0..1, 2, 2)).unwrap();
    let replacement = start_rx.recv().await.expect("replacement starts");
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "old:0:10"
    ));
    assert!(
        replacement
            .respond
            .send(Ok(vec![ready_tile(
                &replacement.batch.requests[0],
                "oversize",
                128,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().budget_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("oversize replacement is rejected");

    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Stale(value) if value == "old:0:10"
    ));
    assert_eq!(source.diagnostics().current_tiles, 1);
    assert_eq!(
        source.diagnostics().current_accounted_bytes,
        accounted_tile_bytes(2, 1, 64)
    );
    let metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(metadata.active_batches, 0);
    assert_eq!(metadata.latest_attempts, 0);
    assert_eq!(metadata.failed_keys, 1);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn tiled_subscribe_and_snapshot_returns_current_revision_and_live_lease() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(2, 1);
    config.max_tiles = 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("one loader request starts");
    let retained = source.snapshot();
    let retained_revisions = retained.revisions();
    assert!(matches!(
        retained.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Loading
    ));

    let observed_source = source.clone();
    let (change_tx, mut change_rx) = mpsc::channel(2);
    let binding = TableDataSource::subscribe_and_snapshot(
        &source,
        Arc::new(move |change| {
            let snapshot = observed_source.snapshot();
            let ready = matches!(
                snapshot.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "published:0:10"
            );
            change_tx
                .try_send((change, snapshot.revisions(), ready))
                .expect("one completion change fits bounded observer channel");
        }),
    )
    .unwrap();
    assert_eq!(binding.snapshot.revisions(), retained_revisions);
    let _subscription = binding.subscription;
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "published",
                1,
            )]))
            .is_ok()
    );
    let (change, observed_revisions, observed_ready) =
        tokio::time::timeout(Duration::from_secs(1), change_rx.recv())
            .await
            .expect("completion change is delivered")
            .expect("observer remains subscribed");
    let TableChangeSet::Data(change) = change else {
        panic!("tiled completion must publish a data change");
    };
    assert_eq!(observed_revisions, change.revisions);
    assert!(
        observed_ready,
        "callback observes new snapshot, not old state"
    );
    assert_eq!(retained.revisions(), retained_revisions);
    assert!(matches!(
        retained.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Loading
    ));
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "published:0:10"
    ));
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        change_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    let ready_retained = source.snapshot();
    let ready_revisions = ready_retained.revisions();
    lease.publish(exact_demand(2..4, 0..1, 2, 1)).unwrap();
    let replacement = start_rx.recv().await.expect("evicting replacement starts");
    assert!(
        replacement
            .respond
            .send(Ok(vec![ready_tile(
                &replacement.batch.requests[0],
                "replacement",
                1,
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().evictions != 1
            || !matches!(
                source.snapshot().cell(TableIndex::new(2), TableIndex::ZERO, &10),
                TableLoadState::Ready(value) if value == "replacement:2:10"
            )
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement publishes after evicting current cache origin");
    assert_eq!(ready_retained.revisions(), ready_revisions);
    assert!(matches!(
        ready_retained.cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "published:0:10"
    ));
}

#[tokio::test]
async fn added_only_cache_hit_notifies_once_and_epoch_only_hit_stays_silent() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(2, 1),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let initial = start_rx.recv().await.expect("initial cache origin starts");
    assert!(
        initial
            .respond
            .send(Ok(vec![ready_tile(
                &initial.batch.requests[0],
                "cached",
                1
            )]))
            .is_ok()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().current_tiles != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cache origin is ready");
    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().desired_tiles != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("origin is no longer projected");

    let (change_tx, mut change_rx) = mpsc::channel(2);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            change_tx
                .try_send(change)
                .expect("bounded cache-hit change channel");
        }))
        .unwrap()
        .subscription;
    let cache_hits = source.diagnostics().cache_hits;
    lease.publish(exact_demand(0..2, 0..1, 2, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), change_rx.recv())
        .await
        .expect("added-only cache reuse publishes material readiness")
        .expect("observer remains subscribed");
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "cached:0:10"
    ));
    assert!(source.diagnostics().cache_hits > cache_hits);
    assert!(matches!(
        start_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    let revisions = source.snapshot().revisions();
    let cache_hits = source.diagnostics().cache_hits;
    lease.publish(exact_demand(0..2, 0..1, 3, 1)).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while source.diagnostics().cache_hits == cache_hits {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("epoch-only demand reuses the same cache payload");
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(source.snapshot().revisions(), revisions);
    assert!(matches!(
        change_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[test]
fn loading_error_ready_transitions_preserve_actual_table_geometry() {
    let slot = Observable::new(IntegrationSourceSlot::default());
    let mut harness = integration_harness(slot.clone());
    let (start_tx, mut start_rx) = mpsc::channel(3);
    let source = attach_integration_source(
        &mut harness,
        &slot,
        Arc::new(ControlledLoader { starts: start_tx }),
    );
    let initial = take_harness_loader_start(&mut harness, &mut start_rx);
    let (loading_identity, loading_bounds) = integration_cell(&harness);
    assert!(loading_identity.contains("Loading"), "{loading_identity}");

    assert!(
        initial
            .respond
            .send(Err(TableDataError::retryable("integration retryable")))
            .is_ok()
    );
    drive_harness_until(&mut harness, || {
        matches!(
            source.snapshot().row_key(TableIndex::ZERO),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::Retryable
        )
    });
    let (error_identity, error_bounds) = integration_cell(&harness);
    assert!(
        error_identity.contains("RetryableError"),
        "{error_identity}"
    );
    assert_eq!(error_bounds, loading_bounds);

    assert!(matches!(
        source.retry(TableRetryRequest {
            token: IntentToken::new(401).unwrap(),
            data_generation: 1,
            rows: smallvec![AxisRange::from_u64(0, 1).unwrap()],
            columns: ChangedColumns::Keys(smallvec![10]),
        }),
        IntentReceipt::Accepted { .. }
    ));
    let retry = take_harness_loader_start(&mut harness, &mut start_rx);
    assert!(
        retry
            .respond
            .send(Ok(vec![ready_tile(
                &retry.batch.requests[0],
                "integration-ready",
                64,
            )]))
            .is_ok()
    );
    drive_harness_until(&mut harness, || {
        matches!(
            source.snapshot().row_key(TableIndex::ZERO),
            TableLoadState::Ready(1_000)
        )
    });
    let (ready_identity, ready_bounds) = integration_cell(&harness);
    assert!(
        !ready_identity.contains("PlaceholderIdentity"),
        "{ready_identity}"
    );
    assert_eq!(ready_bounds, loading_bounds);
}

#[test]
fn dropping_actual_table_releases_all_tiled_demand_pins() {
    let slot = Observable::new(IntegrationSourceSlot::default());
    let mut harness = integration_harness(slot.clone());
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let source = attach_integration_source(
        &mut harness,
        &slot,
        Arc::new(ControlledLoader { starts: start_tx }),
    );
    let pending = take_harness_loader_start(&mut harness, &mut start_rx);
    drive_harness_until(&mut harness, || {
        source.diagnostics().desired_tiles > 0
            && source.diagnostics().pinned_tiles > 0
            && source.active_demand_relays_for_test() == 1
    });

    slot.set(IntegrationSourceSlot::default());
    harness.pump();
    drive_harness_until(&mut harness, || {
        source.diagnostics().desired_tiles == 0
            && source.diagnostics().pinned_tiles == 0
            && source.active_demand_relays_for_test() == 0
    });
    assert!(
        !pending.cancellation.is_cancelled(),
        "already-started visible work may finish after Table unmount"
    );
    drop(pending);
    harness.advance_time(Duration::from_millis(1));
    harness.pump();
}

#[test]
fn actual_tiled_table_keyboard_corner_reveal_stays_bounded_and_demands_the_target_tile() {
    let slot = Observable::new(IntegrationSourceSlot::default());
    let selection = Arc::new(TableSelectionController::new());
    selection.set_active(
        kui_table::SelectionRevisions::default(),
        TableIndex::ZERO,
        TableIndex::ZERO,
    );
    let mut harness = large_integration_harness(
        slot.clone(),
        TableIndex::new(100_000),
        Arc::clone(&selection),
    );
    let (start_tx, mut start_rx) = mpsc::channel(32);
    let mut config = test_config(32, 8);
    config.max_tiles = 32;
    config.max_accounted_bytes = accounted_tile_budget(32, 8, &[64; 32]);
    config.max_retries = 0;
    let source = attach_large_integration_source(
        &mut harness,
        &slot,
        Arc::new(ControlledLoader { starts: start_tx }),
        TableIndex::new(1_000_000),
        config.clone(),
    );
    let initial = take_harness_loader_start(&mut harness, &mut start_rx);
    let mut held = vec![initial];

    harness.tab();
    harness.press_key_with(
        Key::Named(NamedKey::End),
        Modifiers {
            shift: true,
            control: !cfg!(target_os = "macos"),
            super_key: cfg!(target_os = "macos"),
            ..Modifiers::default()
        },
    );
    harness.pump();

    let corner_row = TableIndex::new(999_999);
    let corner_column = TableIndex::new(99_999);
    let corner_key = 100_009_u64;
    let mut corner_request = None;
    for _ in 0..128 {
        while let Ok(pending) = start_rx.try_recv() {
            if pending.batch.requests.iter().any(|request| {
                request.rows.contains(corner_row)
                    && request
                        .key
                        .columns
                        .iter()
                        .any(|(column, key)| *column == corner_column && *key == corner_key)
            }) {
                corner_request = Some(pending);
                break;
            }
            held.push(pending);
        }
        if corner_request.is_some() {
            break;
        }
        harness.advance_time(Duration::from_millis(1));
        harness.pump();
    }
    let corner_request = corner_request.expect("keyboard reveal demands the unloaded corner tile");
    let corner_coordinates: Vec<_> = corner_request
        .batch
        .requests
        .iter()
        .map(|request| request.key.coordinate)
        .collect();
    let ready = corner_request
        .batch
        .requests
        .iter()
        .map(|request| ready_tile(request, "keyboard-corner", 64))
        .collect();
    assert!(corner_request.respond.send(Ok(ready)).is_ok());
    drive_harness_until(&mut harness, || {
        matches!(
            source.snapshot().cell(corner_row, corner_column, &corner_key),
            TableLoadState::Ready(value) if value.starts_with("keyboard-corner")
        )
    });

    let snapshot = selection.snapshot();
    assert_eq!(snapshot.cells.active, Some((corner_row, corner_column)));
    assert_eq!(snapshot.cells.regions.region_count(), 1);
    assert!(!corner_coordinates.is_empty());
    let tiled = source.diagnostics();
    assert!(tiled.request_starts > 0);
    assert!(tiled.desired_tiles > 0);
    assert!(tiled.pinned_tiles > 0);
    assert!(tiled.pinned_tiles <= tiled.desired_tiles);
    assert!(tiled.current_tiles > 0);
    assert!(tiled.current_tiles <= config.max_tiles);
    assert!(tiled.current_accounted_bytes <= config.max_accounted_bytes);
    let table = integration_table(&mut harness).diagnostics_snapshot();
    assert!(
        table.realized_body_cells <= table.retained_window_cell_capacity + table.pinned_body_cells
    );
    assert!(table.source_cell_reads <= table.retained_window_cell_capacity * 3 + 1);
    assert_eq!(table.pinned_body_cells, 1);
    assert_eq!(table.pinned_headers, 1);
    drop(held);
}

#[test]
fn actual_tiled_table_edge_autoscroll_keeps_demand_cache_and_realization_bounded() {
    let slot = Observable::new(IntegrationSourceSlot::default());
    let selection = Arc::new(TableSelectionController::new());
    let mut harness = large_integration_harness(
        slot.clone(),
        TableIndex::new(100_000),
        Arc::clone(&selection),
    );
    let (start_tx, mut start_rx) = mpsc::channel(64);
    let mut config = test_config(16, 4);
    config.max_tiles = 32;
    config.max_accounted_bytes = accounted_tile_budget(16, 4, &[64; 32]);
    config.max_retries = 0;
    let source = attach_large_integration_source(
        &mut harness,
        &slot,
        Arc::new(ControlledLoader { starts: start_tx }),
        TableIndex::new(1_000_000),
        config.clone(),
    );
    let mut requested_coordinates = HashSet::new();
    let mut respond_available = |starts: &mut mpsc::Receiver<PendingBatch>| {
        while let Ok(pending) = starts.try_recv() {
            let ready = pending
                .batch
                .requests
                .iter()
                .map(|request| {
                    requested_coordinates.insert(request.key.coordinate);
                    ready_tile(request, "edge-scroll", 64)
                })
                .collect();
            assert!(pending.respond.send(Ok(ready)).is_ok());
        }
    };
    for _ in 0..8 {
        respond_available(&mut start_rx);
        harness.advance_time(Duration::from_millis(1));
        harness.pump();
    }
    let before = integration_table(&mut harness).position();

    harness.mouse_down(MouseButton::Left, 200.0, 100.0);
    harness.move_mouse(360.0, 295.0);
    assert!(harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 1);
    for _ in 0..120 {
        respond_available(&mut start_rx);
        harness.advance_time(Duration::from_millis(16));
        harness.pump();
    }
    respond_available(&mut start_rx);
    drive_harness_until(&mut harness, || {
        respond_available(&mut start_rx);
        let diagnostics = source.diagnostics();
        diagnostics.current_tiles > 0
            && diagnostics.desired_tiles > 0
            && diagnostics.pinned_tiles > 0
    });

    let after = integration_table(&mut harness).position();
    assert!(after.rows.leading() > before.rows.leading());
    assert!(
        selection
            .snapshot()
            .cells
            .active
            .is_some_and(|(row, _)| row > TableIndex::new(2)),
    );
    assert!(
        requested_coordinates
            .iter()
            .any(|coordinate| coordinate.row_tile > 0),
        "autoscroll must drive real loader demand beyond the initial row tile",
    );
    let tiled = source.diagnostics();
    assert!(tiled.request_starts > 0);
    assert!(tiled.desired_tiles > 0);
    assert!(tiled.pinned_tiles > 0);
    assert!(tiled.pinned_tiles <= tiled.desired_tiles);
    assert!(tiled.current_tiles > 0);
    assert!(tiled.current_tiles <= config.max_tiles);
    assert!(tiled.current_accounted_bytes <= config.max_accounted_bytes);
    let table = integration_table(&mut harness).diagnostics_snapshot();
    assert!(
        table.realized_body_cells <= table.retained_window_cell_capacity + table.pinned_body_cells
    );
    assert_eq!(table.pinned_body_cells, 1);
    assert_eq!(table.pinned_headers, 1);

    harness.mouse_up(MouseButton::Left, 360.0, 295.0);
    assert!(!harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
}

#[tokio::test]
async fn repeated_failure_history_keeps_worker_and_error_metadata_bounded() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let mut config = test_config(1, 1);
    config.max_retries = 0;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(100),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();

    for epoch in 1..=16 {
        let row = epoch - 1;
        lease
            .publish(exact_demand(row..row + 1, 0..1, epoch, 1))
            .unwrap();
        let pending = start_rx.recv().await.expect("historical attempt starts");
        assert!(
            pending
                .respond
                .send(Err(TableDataError::new(
                    kui_table::TableErrorKind::Permanent,
                    "bounded history",
                )))
                .is_ok()
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            while !matches!(
                source.snapshot().cell(TableIndex::new(row), TableIndex::ZERO, &10),
                TableLoadState::Error(ref error)
                    if error.kind == kui_table::TableErrorKind::Permanent
            ) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("current historical error publishes");
        let metadata = source.worker_metadata_for_test().await.unwrap();
        assert_eq!(metadata.live_leases, 1);
        assert_eq!(metadata.desired_tiles, 1);
        assert_eq!(metadata.latest_attempts, 0);
        assert_eq!(metadata.active_batches, 0);
        assert_eq!(metadata.queued_batches, 0);
        assert_eq!(metadata.retry_counts, 0);
        assert_eq!(metadata.scheduled_retries, 0);
        assert!(source.transient_error_entry_count_for_test() <= 2);
    }

    lease.suspend().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if metadata.desired_tiles == 0
                && metadata.latest_attempts == 0
                && metadata.active_batches == 0
                && metadata.retry_counts == 0
                && metadata.scheduled_retries == 0
                && source.transient_error_entry_count_for_test() == 0
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("suspension prunes the last bounded historical error");
}

fn owned_string_load_state(state: TableLoadState<&String>) -> TableLoadState<String> {
    match state {
        TableLoadState::Loading => TableLoadState::Loading,
        TableLoadState::Ready(value) => TableLoadState::Ready(value.clone()),
        TableLoadState::Stale(value) => TableLoadState::Stale(value.clone()),
        TableLoadState::Empty => TableLoadState::Empty,
        TableLoadState::Error(error) => TableLoadState::Error(error),
    }
}

#[derive(Debug, PartialEq)]
struct CompletionObservation {
    revisions: DataRevisions,
    demand_generation: u64,
    row_count: TableIndex,
    committed: kui_table::CommittedDataState<u64>,
    row_keys: Vec<TableLoadState<u64>>,
    cells: Vec<TableLoadState<String>>,
    diagnostics: kui_table::TiledSourceDiagnostics,
    metadata: kui_table::TiledWorkerMetadataForTest,
}

async fn wait_for_completion_settlement(source: &TiledTableDataSource<String, u64, u64>) {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let metadata = source.worker_metadata_for_test().await.unwrap();
            if source.diagnostics().in_flight == 0
                && metadata.latest_attempts == 0
                && metadata.active_batches == 0
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("completion must settle without wall-clock sleeping");
}

async fn observe_ready_completion(prepared: bool) -> CompletionObservation {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(8),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(2, 1),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..2, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("one loader request starts");
    let mut preparation = if prepared {
        Some(source.prepare_next_tile_completion().await.unwrap())
    } else {
        None
    };
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "parity",
                32,
            )]))
            .is_ok()
    );
    if let Some(preparation) = preparation.as_mut() {
        preparation.wait_until_prepared().await.unwrap();
    }
    if let Some(preparation) = preparation {
        preparation.publish_prepared_completion().unwrap();
    }
    wait_for_completion_settlement(&source).await;
    let snapshot = source.snapshot();
    CompletionObservation {
        revisions: snapshot.revisions(),
        demand_generation: snapshot.demand_generation(),
        row_count: snapshot.row_count(),
        committed: snapshot.committed_state().clone(),
        row_keys: (0..2)
            .map(|row| snapshot.row_key(TableIndex::new(row)))
            .collect(),
        cells: (0..2)
            .map(|row| {
                owned_string_load_state(snapshot.cell(TableIndex::new(row), TableIndex::ZERO, &10))
            })
            .collect(),
        diagnostics: source.diagnostics(),
        metadata: source.worker_metadata_for_test().await.unwrap(),
    }
}

#[tokio::test]
async fn prepared_completion_uses_the_same_snapshot_and_diagnostics_as_normal_completion() {
    let normal = observe_ready_completion(false).await;
    let prepared = observe_ready_completion(true).await;

    assert_eq!(prepared, normal);
    assert_eq!(prepared.revisions.content, 1);
    assert_eq!(prepared.row_count, TableIndex::new(8));
    assert_eq!(
        prepared.row_keys,
        [TableLoadState::Ready(1_000), TableLoadState::Ready(1_001)]
    );
    assert_eq!(
        prepared.cells,
        [
            TableLoadState::Ready("parity:0:10".to_owned()),
            TableLoadState::Ready("parity:1:10".to_owned()),
        ]
    );
}

#[tokio::test]
async fn prepared_completion_rejects_stale_generation_like_normal_completion() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(8),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let pending = start_rx
        .recv()
        .await
        .expect("generation-one request starts");
    let mut preparation = source.prepare_next_tile_completion().await.unwrap();
    assert!(
        pending
            .respond
            .send(Ok(vec![
                ready_tile(&pending.batch.requests[0], "stale", 1,)
            ]))
            .is_ok()
    );
    preparation.wait_until_prepared().await.unwrap();
    assert_eq!(source.snapshot().demand_generation(), 1);
    assert!(matches!(
        source.refresh(IntentToken::new(9_001).unwrap()),
        IntentReceipt::Accepted { .. }
    ));
    preparation.publish_prepared_completion().unwrap();

    tokio::time::timeout(Duration::from_secs(1), async {
        while source.snapshot().demand_generation() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("queued refresh supersedes the prepared generation");
    wait_for_completion_settlement(&source).await;
    assert!(!matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "stale:0:10"
    ));
    assert_eq!(source.diagnostics().current_tiles, 0);
    assert_eq!(source.diagnostics().current_accounted_bytes, 0);
}

#[tokio::test]
async fn prepared_completion_emits_exactly_one_real_change() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(8),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap();
    let (change_tx, mut change_rx) = mpsc::channel(2);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            change_tx
                .try_send(change)
                .expect("one prepared completion change fits");
        }))
        .unwrap()
        .subscription;
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("one loader request starts");
    let mut preparation = source.prepare_next_tile_completion().await.unwrap();
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "single-change",
                1,
            )]))
            .is_ok()
    );
    preparation.wait_until_prepared().await.unwrap();
    assert!(matches!(
        change_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(source.snapshot().revisions(), DataRevisions::default());
    preparation
        .publish_prepared_completion_and_wait()
        .await
        .unwrap();
    assert_eq!(source.snapshot().revisions().content, 1);

    let change = tokio::time::timeout(Duration::from_secs(1), change_rx.recv())
        .await
        .expect("released production transaction publishes")
        .expect("observer stays subscribed");
    assert!(matches!(
        change,
        TableChangeSet::Data(ref data)
            if data.sequence == 1 && data.revisions.content == 1
    ));
    wait_for_completion_settlement(&source).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        change_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn prepared_completion_never_bypasses_cache_budget_or_inflight_accounting() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let mut config = test_config(1, 1);
    config.max_accounted_bytes = accounted_tile_bytes(1, 1, 64) - 1;
    let source = TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(8),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts: start_tx }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        config,
    )
    .unwrap();
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("oversize request starts");
    let mut preparation = source.prepare_next_tile_completion().await.unwrap();
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "oversize-prepared",
                64,
            )]))
            .is_ok()
    );
    preparation.wait_until_prepared().await.unwrap();
    let paused = source.diagnostics();
    assert_eq!(paused.in_flight, 1);
    assert_eq!(paused.current_tiles, 0);
    assert_eq!(paused.current_accounted_bytes, 0);
    preparation.publish_prepared_completion().unwrap();

    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
            TableLoadState::Error(ref error)
                if error.kind == kui_table::TableErrorKind::BudgetExceeded
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("released transaction applies the real cache budget");
    wait_for_completion_settlement(&source).await;
    let settled = source.diagnostics();
    assert_eq!(settled.in_flight, 0);
    assert_eq!(settled.current_tiles, 0);
    assert_eq!(settled.current_accounted_bytes, 0);
    assert_eq!(settled.budget_rejections, 1);
    let settled_metadata = source.worker_metadata_for_test().await.unwrap();
    assert_eq!(settled_metadata.latest_attempts, 0);
    assert_eq!(settled_metadata.active_batches, 0);
}

fn prepared_gate_source(
    starts: mpsc::Sender<PendingBatch>,
) -> TiledTableDataSource<String, u64, u64> {
    TiledTableDataSource::<String, u64, u64>::new(
        TableIndex::new(8),
        DataRevisions::default(),
        1,
        RuntimeContext::new(tokio::runtime::Handle::current()),
        Arc::new(ControlledLoader { starts }),
        Arc::new(ImmediateClock),
        Arc::new(ZeroJitter),
        test_config(1, 1),
    )
    .unwrap()
}

async fn assert_prepared_gate_would_block(source: &TiledTableDataSource<String, u64, u64>) {
    let result = tokio::time::timeout(
        Duration::from_millis(100),
        source.prepare_next_tile_completion(),
    )
    .await
    .expect("reservation rejection must not wait for the worker mailbox");
    let error = match result {
        Ok(_) => panic!("only one prepared completion may be reserved source-wide"),
        Err(error) => error,
    };
    assert_eq!(error.kind, kui_table::TableErrorKind::WouldBlock);
}

#[tokio::test]
async fn second_prepared_completion_arm_is_rejected_before_trigger_without_worker_progress() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let source = prepared_gate_source(start_tx);
    let first = source.prepare_next_tile_completion().await.unwrap();
    let worker_release = source.block_worker_for_test().await.unwrap();

    assert_prepared_gate_would_block(&source).await;

    drop(first);
    drop(worker_release);
}

#[tokio::test]
async fn second_prepared_completion_arm_is_rejected_while_first_is_paused() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let source = prepared_gate_source(start_tx);
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let pending = start_rx.recv().await.expect("one loader request starts");
    let mut first = source.prepare_next_tile_completion().await.unwrap();
    assert!(
        pending
            .respond
            .send(Ok(vec![ready_tile(
                &pending.batch.requests[0],
                "paused-exclusive",
                1,
            )]))
            .is_ok()
    );
    first.wait_until_prepared().await.unwrap();

    assert_prepared_gate_would_block(&source).await;

    drop(first);
}

#[tokio::test]
async fn dropping_prepared_completion_before_trigger_allows_rearm_without_a_completion() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let source = prepared_gate_source(start_tx);
    let first = source.prepare_next_tile_completion().await.unwrap();

    drop(first);

    let second = tokio::time::timeout(
        Duration::from_secs(1),
        source.prepare_next_tile_completion(),
    )
    .await
    .expect("rearm must not require an unrelated loader completion")
    .expect("a dropped untriggered reservation is immediately reusable");
    drop(second);
}

#[tokio::test]
async fn dropping_paused_prepared_completion_resumes_worker_and_allows_later_rearm() {
    let (start_tx, mut start_rx) = mpsc::channel(2);
    let source = prepared_gate_source(start_tx);
    let lease = source.open_demand();
    lease.publish(exact_demand(0..1, 0..1, 1, 1)).unwrap();
    let first_pending = start_rx.recv().await.expect("first loader request starts");
    let mut first = source.prepare_next_tile_completion().await.unwrap();
    assert!(
        first_pending
            .respond
            .send(Ok(vec![ready_tile(
                &first_pending.batch.requests[0],
                "drop-paused-first",
                1,
            )]))
            .is_ok()
    );
    first.wait_until_prepared().await.unwrap();

    drop(first);

    let mut second = tokio::time::timeout(
        Duration::from_secs(1),
        source.prepare_next_tile_completion(),
    )
    .await
    .expect("reservation must clear after the paused handle is dropped")
    .expect("a later completion can be prepared");
    wait_for_completion_settlement(&source).await;
    assert!(matches!(
        source.snapshot().cell(TableIndex::ZERO, TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "drop-paused-first:0:10"
    ));

    lease.publish(exact_demand(1..2, 0..1, 2, 1)).unwrap();
    let second_pending = start_rx.recv().await.expect("second loader request starts");
    assert!(
        second_pending
            .respond
            .send(Ok(vec![ready_tile(
                &second_pending.batch.requests[0],
                "drop-paused-second",
                1,
            )]))
            .is_ok()
    );
    second.wait_until_prepared().await.unwrap();

    drop(second);

    wait_for_completion_settlement(&source).await;
    assert!(matches!(
        source
            .snapshot()
            .cell(TableIndex::new(1), TableIndex::ZERO, &10),
        TableLoadState::Ready(value) if value == "drop-paused-second:1:10"
    ));
}

#[cfg(feature = "bench-internals")]
#[tokio::test]
async fn reused_completion_gate_holds_each_completion_until_it_is_published() {
    let (start_tx, mut start_rx) = mpsc::channel(1);
    let source = prepared_gate_source(start_tx);
    let gate = source.tile_completion_gate();
    let lease = source.open_demand();
    for (row, label) in [(0_u64, "reused-gate-first"), (1, "reused-gate-second")] {
        lease
            .publish(exact_demand(row..row + 1, 0..1, row + 1, 1))
            .unwrap();
        let pending = start_rx.recv().await.expect("one loader request starts");
        gate.arm().unwrap();
        assert_eq!(
            gate.arm().unwrap_err().kind,
            kui_table::TableErrorKind::WouldBlock,
            "an armed gate holds one completion at a time",
        );
        assert!(
            pending
                .respond
                .send(Ok(vec![ready_tile(&pending.batch.requests[0], label, 1)]))
                .is_ok()
        );
        tokio::time::timeout(Duration::from_secs(1), gate.wait_until_prepared())
            .await
            .expect("the armed gate holds the loader's completion")
            .unwrap();
        let paused = source.snapshot().revisions();
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert_eq!(source.snapshot().revisions(), paused);
        assert_eq!(source.diagnostics().in_flight, 1);

        tokio::time::timeout(Duration::from_secs(1), gate.publish_and_wait())
            .await
            .expect("the released completion finishes its transaction")
            .unwrap();
        assert_eq!(source.snapshot().revisions().content, paused.content + 1);
        let expected = format!("{label}:{row}:10");
        assert!(matches!(
            source.snapshot().cell(TableIndex::new(row), TableIndex::ZERO, &10),
            TableLoadState::Ready(value) if value == expected.as_str()
        ));
    }
}

#[cfg(feature = "bench-internals")]
#[tokio::test]
async fn reused_completion_gate_ends_its_wait_when_the_worker_stops() {
    let (start_tx, _start_rx) = mpsc::channel(1);
    let source = prepared_gate_source(start_tx);
    let gate = source.tile_completion_gate();
    assert!(
        gate.publish_and_wait().await.is_err(),
        "an idle gate holds nothing to release",
    );
    gate.arm().unwrap();

    drop(source);

    let result = tokio::time::timeout(Duration::from_secs(1), gate.wait_until_prepared())
        .await
        .expect("a stopped worker ends the wait");
    assert!(result.is_err());
    assert!(gate.arm().is_err());
}
