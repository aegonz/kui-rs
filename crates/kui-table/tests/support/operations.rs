//! Deterministic operation sources for host-routed Table interaction tests.
//!
//! Intents are recorded independently from snapshot publication so tests can
//! model delayed acceptance, rejection, coalesced acknowledgements, and source
//! replacement without relying on production in-memory source timing.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;
use kui::component::AnyView;
use kui::component::primitives::Empty;
use kui::composites::{
    AxisExtents, AxisMeasurement, AxisPosition, AxisRange, ScrollPhysics, ScrollbarVisibility,
    TableIndex,
};
use kui::layout::Size;
use kui::state::Observable;
use kui::{DynView, Reactive, ReactiveContext};
use kui_table::testing::DeterministicIntentTokens;
use kui_table::{
    ColumnCapabilities, ColumnChangeKind, ColumnChangeSet, ColumnLayoutSnapshot,
    ColumnLayoutSummary, ColumnMeasurementBatch, ColumnMetricDamage, ColumnResizeBounds,
    ColumnRevisions, ColumnWidth, CommittedDataState, CommittedSort, DataChangeKind, DataChangeSet,
    DataRevisions, IntentReceipt, IntentToken, ReorderRequest, ResizeRequest, SortRequest, Table,
    TableChangeListener, TableChangeSet, TableColumnBinding, TableColumnDescriptor,
    TableColumnSnapshot, TableColumnSource, TableDataBinding, TableDataError, TableDataSnapshot,
    TableDataSource, TableDemandLease, TableDemandReceiver, TableDemandRetentionPolicy,
    TableErrorKind, TableLoadState, TableRetryRequest, table_demand_channel,
};
use kui_test::Harness;
use parking_lot::Mutex as ParkingMutex;
use rustc_hash::FxHashMap;
use smallvec::smallvec;

use super::controlled::ListenerHub;

const DEFAULT_WIDTH: f64 = 80.0;
const RESIZE_MINIMUM: f64 = 24.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReceiptBehavior {
    #[default]
    Accept,
    Reject,
    MismatchedToken,
}

fn receipt(behavior: ReceiptBehavior, token: IntentToken) -> IntentReceipt {
    match behavior {
        ReceiptBehavior::Accept => IntentReceipt::committed(token),
        ReceiptBehavior::Reject => IntentReceipt::rejected(
            token,
            TableDataError::invalid("controlled operation rejected"),
        ),
        ReceiptBehavior::MismatchedToken => {
            let mismatched = token
                .get()
                .checked_add(1)
                .filter(|value| *value != 0)
                .unwrap_or(1);
            IntentReceipt::committed(
                IntentToken::new(mismatched).expect("mismatched token is nonzero"),
            )
        }
    }
}

#[derive(Clone)]
struct OperationDataSnapshot {
    rows: TableIndex,
    columns: TableIndex,
    revisions: DataRevisions,
    demand_generation: u64,
    cell: String,
    committed: CommittedDataState<u64>,
}

impl TableDataSnapshot<String, u64, u64> for OperationDataSnapshot {
    fn revisions(&self) -> DataRevisions {
        self.revisions
    }

    fn demand_generation(&self) -> u64 {
        self.demand_generation
    }

    fn row_count(&self) -> TableIndex {
        self.rows
    }

    fn row_key(&self, row: TableIndex) -> TableLoadState<u64> {
        if row < self.rows {
            TableLoadState::Ready(row.get())
        } else {
            TableLoadState::Empty
        }
    }

    fn cell(
        &self,
        row: TableIndex,
        display_column: TableIndex,
        _column: &u64,
    ) -> TableLoadState<&String> {
        if row >= self.rows || display_column >= self.columns {
            TableLoadState::Empty
        } else {
            TableLoadState::Ready(&self.cell)
        }
    }

    fn committed_state(&self) -> &CommittedDataState<u64> {
        &self.committed
    }
}

struct OperationDataInner {
    snapshot: ArcSwap<OperationDataSnapshot>,
    sequence: ParkingMutex<u64>,
    changes: ListenerHub<TableChangeSet<u64>>,
    demands: ParkingMutex<Vec<TableDemandReceiver<u64>>>,
    sort_behavior: ParkingMutex<ReceiptBehavior>,
    sort_requests: ParkingMutex<Vec<SortRequest<u64>>>,
}

#[derive(Clone)]
pub struct OperationDataSource {
    inner: Arc<OperationDataInner>,
}

impl OperationDataSource {
    fn new(rows: u64, columns: u64) -> Self {
        Self {
            inner: Arc::new(OperationDataInner {
                snapshot: ArcSwap::from_pointee(OperationDataSnapshot {
                    rows: TableIndex::new(rows),
                    columns: TableIndex::new(columns),
                    revisions: DataRevisions::default(),
                    demand_generation: 0,
                    cell: "cell".to_owned(),
                    committed: CommittedDataState::default(),
                }),
                sequence: ParkingMutex::new(0),
                changes: ListenerHub::default(),
                demands: ParkingMutex::new(Vec::new()),
                sort_behavior: ParkingMutex::new(ReceiptBehavior::Accept),
                sort_requests: ParkingMutex::new(Vec::new()),
            }),
        }
    }

    pub fn set_sort_behavior(&self, behavior: ReceiptBehavior) {
        *self.inner.sort_behavior.lock() = behavior;
    }

    pub fn sort_requests(&self) -> Vec<SortRequest<u64>> {
        self.inner.sort_requests.lock().clone()
    }

    pub fn commit_last_sort(&self) {
        let request = self
            .inner
            .sort_requests
            .lock()
            .last()
            .cloned()
            .expect("a sort request must be recorded before commit");
        let old = self.inner.snapshot.load_full();
        let revisions = DataRevisions {
            ordering: old
                .revisions
                .ordering
                .checked_add(1)
                .expect("controlled ordering revision exhausted"),
            ..old.revisions
        };
        let mut committed = old.committed.clone();
        committed.sort = CommittedSort::new(request.descriptors)
            .expect("controlled sort descriptors have unique stable keys");
        self.inner.snapshot.store(Arc::new(OperationDataSnapshot {
            revisions,
            demand_generation: old
                .demand_generation
                .checked_add(1)
                .expect("controlled demand generation exhausted"),
            committed,
            ..(*old).clone()
        }));
        self.inner
            .changes
            .publish(TableChangeSet::Data(DataChangeSet {
                sequence: next_sequence(&self.inner.sequence, "data"),
                revisions,
                kind: DataChangeKind::Ordering,
            }));
    }
}

impl TableDataSource<String, u64, u64> for OperationDataSource {
    fn snapshot(&self) -> Arc<dyn TableDataSnapshot<String, u64, u64>> {
        self.inner.snapshot.load_full()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<u64>>,
    ) -> Result<TableDataBinding<String, u64, u64>, TableDataError> {
        self.inner.changes.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableDataSnapshot<String, u64, u64>> =
                self.inner.snapshot.load_full();
            snapshot
        })
    }

    fn open_demand(&self) -> TableDemandLease<u64> {
        let (lease, receiver) = table_demand_channel(TableDemandRetentionPolicy::Unbounded);
        self.inner.demands.lock().push(receiver);
        lease
    }

    fn request_sort(&self, request: SortRequest<u64>) -> IntentReceipt {
        let token = request.token;
        self.inner.sort_requests.lock().push(request);
        receipt(*self.inner.sort_behavior.lock(), token)
    }

    fn refresh(&self, token: IntentToken) -> IntentReceipt {
        IntentReceipt::committed(token)
    }

    fn retry(&self, request: TableRetryRequest<u64>) -> IntentReceipt {
        IntentReceipt::committed(request.token)
    }
}

#[derive(Clone)]
struct OperationColumnSnapshot {
    order: Arc<[u64]>,
    widths: Arc<FxHashMap<u64, f64>>,
    revisions: ColumnRevisions,
    inverse_enabled: bool,
    capabilities: ColumnCapabilities,
    metrics: kui::composites::AxisExtentSnapshot,
    layout_calls: Arc<AtomicU64>,
}

impl OperationColumnSnapshot {
    fn new(
        order: Arc<[u64]>,
        widths: Arc<FxHashMap<u64, f64>>,
        revisions: ColumnRevisions,
        inverse_enabled: bool,
        capabilities: ColumnCapabilities,
        layout_calls: Arc<AtomicU64>,
    ) -> Self {
        let count = TableIndex::new(order.len() as u64);
        let base = AxisExtents::estimated(count, DEFAULT_WIDTH)
            .expect("controlled column geometry is valid")
            .snapshot();
        let measurements = order
            .iter()
            .enumerate()
            .map(|(index, key)| AxisMeasurement {
                index: TableIndex::new(index as u64),
                extent: widths.get(key).copied().unwrap_or(DEFAULT_WIDTH),
            })
            .collect::<Vec<_>>();
        let metrics = base
            .applying_measurements(AxisPosition::START, &measurements)
            .expect("controlled metrics are valid")
            .extents;
        Self {
            order,
            widths,
            revisions,
            inverse_enabled,
            capabilities,
            metrics,
            layout_calls,
        }
    }

    fn descriptor_for(&self, column: TableIndex) -> Option<TableColumnDescriptor<String, u64>> {
        let key = *self.order.get(column.get() as usize)?;
        let width = self.widths.get(&key).copied().unwrap_or(DEFAULT_WIDTH);
        Some(TableColumnDescriptor::text(
            key,
            format!("Column {key}"),
            ColumnWidth::fixed(width).expect("controlled width is valid"),
            self.capabilities,
        ))
    }
}

impl TableColumnSnapshot<String, u64> for OperationColumnSnapshot {
    fn revisions(&self) -> ColumnRevisions {
        self.revisions
    }

    fn column_count(&self) -> TableIndex {
        TableIndex::new(self.order.len() as u64)
    }

    fn column_key(&self, column: TableIndex) -> TableLoadState<u64> {
        self.order
            .get(column.get() as usize)
            .copied()
            .map_or(TableLoadState::Empty, TableLoadState::Ready)
    }

    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<String, u64>>> {
        self.descriptor_for(column)
            .map(Arc::new)
            .map_or(TableLoadState::Empty, TableLoadState::Ready)
    }

    fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
        self.metrics.clone()
    }

    fn layout_summary(&self) -> ColumnLayoutSummary {
        ColumnLayoutSummary {
            fixed_and_min_total: self
                .order
                .iter()
                .map(|key| self.widths.get(key).copied().unwrap_or(DEFAULT_WIDTH))
                .sum(),
            ..ColumnLayoutSummary::default()
        }
    }

    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError> {
        self.layout_calls.fetch_add(1, Ordering::Relaxed);
        Ok(ColumnLayoutSnapshot {
            revisions: self.revisions,
            constraint_width,
            metrics: self.metrics.clone(),
            total_estimate: self
                .metrics
                .estimated_total()
                .map_err(|error| TableDataError::invalid(error.to_string()))?,
        })
    }

    fn layout_for_resize_preview(
        &self,
        constraint_width: f64,
        column: &u64,
        observed_index: TableIndex,
        width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        let descriptor = self.descriptor_for(observed_index).ok_or_else(|| {
            TableDataError::new(
                TableErrorKind::StaleIntent,
                "test resize column disappeared",
            )
        })?;
        if descriptor.key() != column {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "test resize key moved",
            ));
        }
        let bounds = descriptor.capabilities().resize_bounds.ok_or_else(|| {
            TableDataError::new(TableErrorKind::StaleIntent, "test column is not resizable")
        })?;
        let committed = ColumnLayoutSnapshot {
            revisions: self.revisions,
            constraint_width,
            metrics: self.metrics.clone(),
            total_estimate: self
                .metrics
                .estimated_total()
                .map_err(|error| TableDataError::invalid(error.to_string()))?,
        };
        committed.sparse_resize_preview(observed_index, bounds.clamp(width)?)
    }

    fn display_index_of(&self, key: &u64) -> Option<TableIndex> {
        self.inverse_enabled
            .then(|| {
                self.order
                    .iter()
                    .position(|candidate| candidate == key)
                    .map(|index| TableIndex::new(index as u64))
            })
            .flatten()
    }
}

struct OperationColumnInner {
    snapshot: ArcSwap<OperationColumnSnapshot>,
    sequence: ParkingMutex<u64>,
    changes: ListenerHub<TableChangeSet<u64>>,
    resize_behavior: ParkingMutex<ReceiptBehavior>,
    reorder_behavior: ParkingMutex<ReceiptBehavior>,
    resize_requests: ParkingMutex<Vec<ResizeRequest<u64>>>,
    reorder_requests: ParkingMutex<Vec<ReorderRequest<u64>>>,
    layout_calls: Arc<AtomicU64>,
}

#[derive(Clone)]
pub struct OperationColumnSource {
    inner: Arc<OperationColumnInner>,
}

impl OperationColumnSource {
    fn new(columns: u64) -> Self {
        let order: Arc<[u64]> = (0..columns).collect::<Vec<_>>().into();
        let widths = Arc::new(FxHashMap::default());
        let layout_calls = Arc::new(AtomicU64::new(0));
        Self {
            inner: Arc::new(OperationColumnInner {
                snapshot: ArcSwap::from_pointee(OperationColumnSnapshot::new(
                    order,
                    widths,
                    ColumnRevisions::default(),
                    true,
                    ColumnCapabilities {
                        sortable: true,
                        resize_bounds: Some(
                            ColumnResizeBounds::new(RESIZE_MINIMUM, None)
                                .expect("controlled resize policy is valid"),
                        ),
                        reorderable: true,
                        row_header: false,
                    },
                    Arc::clone(&layout_calls),
                )),
                sequence: ParkingMutex::new(0),
                changes: ListenerHub::default(),
                resize_behavior: ParkingMutex::new(ReceiptBehavior::Accept),
                reorder_behavior: ParkingMutex::new(ReceiptBehavior::Accept),
                resize_requests: ParkingMutex::new(Vec::new()),
                reorder_requests: ParkingMutex::new(Vec::new()),
                layout_calls,
            }),
        }
    }

    pub fn layout_calls(&self) -> u64 {
        self.inner.layout_calls.load(Ordering::Relaxed)
    }

    pub fn set_resize_behavior(&self, behavior: ReceiptBehavior) {
        *self.inner.resize_behavior.lock() = behavior;
    }

    pub fn set_reorder_behavior(&self, behavior: ReceiptBehavior) {
        *self.inner.reorder_behavior.lock() = behavior;
    }

    pub fn resize_requests(&self) -> Vec<ResizeRequest<u64>> {
        self.inner.resize_requests.lock().clone()
    }

    pub fn reorder_requests(&self) -> Vec<ReorderRequest<u64>> {
        self.inner.reorder_requests.lock().clone()
    }

    pub fn set_inverse_enabled(&self, enabled: bool) {
        let old = self.inner.snapshot.load_full();
        self.inner
            .snapshot
            .store(Arc::new(OperationColumnSnapshot::new(
                Arc::clone(&old.order),
                Arc::clone(&old.widths),
                old.revisions,
                enabled,
                old.capabilities,
                Arc::clone(&self.inner.layout_calls),
            )));
    }

    pub fn set_capabilities(&self, capabilities: ColumnCapabilities) {
        let old = self.inner.snapshot.load_full();
        self.inner
            .snapshot
            .store(Arc::new(OperationColumnSnapshot::new(
                Arc::clone(&old.order),
                Arc::clone(&old.widths),
                old.revisions,
                old.inverse_enabled,
                capabilities,
                Arc::clone(&self.inner.layout_calls),
            )));
    }

    pub fn commit_resize(&self, column: u64, requested_width: f64) {
        let old = self.inner.snapshot.load_full();
        let index = old
            .order
            .iter()
            .position(|candidate| *candidate == column)
            .map(|index| TableIndex::new(index as u64))
            .expect("controlled resize key exists");
        let width = ColumnResizeBounds::new(RESIZE_MINIMUM, None)
            .expect("controlled resize policy is valid")
            .clamp(requested_width)
            .expect("controlled resize width is finite");
        let mut widths = (*old.widths).clone();
        widths.insert(column, width);
        let revisions = ColumnRevisions {
            metrics: old
                .revisions
                .metrics
                .checked_add(1)
                .expect("controlled metric revision exhausted"),
            ..old.revisions
        };
        self.inner
            .snapshot
            .store(Arc::new(OperationColumnSnapshot::new(
                Arc::clone(&old.order),
                Arc::new(widths),
                revisions,
                old.inverse_enabled,
                old.capabilities,
                Arc::clone(&self.inner.layout_calls),
            )));
        self.inner
            .changes
            .publish(TableChangeSet::Columns(ColumnChangeSet {
                sequence: next_sequence(&self.inner.sequence, "column"),
                revisions,
                kind: ColumnChangeKind::Metrics(smallvec![
                    AxisRange::new(index, index.checked_add(1).expect("column has a successor"))
                        .expect("controlled metric range is valid")
                ]),
                metric_damage: Some(ColumnMetricDamage::Keys(smallvec![column])),
            }));
    }

    pub fn publish_reorder(&self, column: u64, before: Option<u64>) {
        let old = self.inner.snapshot.load_full();
        let mut order = old.order.to_vec();
        let from = order
            .iter()
            .position(|candidate| *candidate == column)
            .expect("controlled reorder key exists");
        order.remove(from);
        let target = before
            .and_then(|before| order.iter().position(|candidate| *candidate == before))
            .unwrap_or(order.len());
        order.insert(target, column);
        if order.as_slice() == old.order.as_ref() {
            return;
        }
        let revisions = ColumnRevisions {
            order: old
                .revisions
                .order
                .checked_add(1)
                .expect("controlled order revision exhausted"),
            ..old.revisions
        };
        self.inner
            .snapshot
            .store(Arc::new(OperationColumnSnapshot::new(
                order.into(),
                Arc::clone(&old.widths),
                revisions,
                old.inverse_enabled,
                old.capabilities,
                Arc::clone(&self.inner.layout_calls),
            )));
        self.inner
            .changes
            .publish(TableChangeSet::Columns(ColumnChangeSet {
                sequence: next_sequence(&self.inner.sequence, "column"),
                revisions,
                kind: ColumnChangeKind::Order,
                metric_damage: None,
            }));
    }

    pub fn publish_schema(&self) {
        let old = self.inner.snapshot.load_full();
        let revisions = ColumnRevisions {
            schema: old
                .revisions
                .schema
                .checked_add(1)
                .expect("controlled schema revision exhausted"),
            ..old.revisions
        };
        self.inner
            .snapshot
            .store(Arc::new(OperationColumnSnapshot::new(
                Arc::clone(&old.order),
                Arc::clone(&old.widths),
                revisions,
                old.inverse_enabled,
                old.capabilities,
                Arc::clone(&self.inner.layout_calls),
            )));
        self.inner
            .changes
            .publish(TableChangeSet::Columns(ColumnChangeSet {
                sequence: next_sequence(&self.inner.sequence, "column"),
                revisions,
                kind: ColumnChangeKind::Schema,
                metric_damage: None,
            }));
    }

    pub fn commit_last_resize(&self) {
        let request = self
            .inner
            .resize_requests
            .lock()
            .last()
            .cloned()
            .expect("a resize request must be recorded before commit");
        self.commit_resize(request.column, request.width);
    }

    pub fn commit_last_reorder(&self) {
        let request = self
            .inner
            .reorder_requests
            .lock()
            .last()
            .cloned()
            .expect("a reorder request must be recorded before commit");
        self.publish_reorder(request.column, request.before);
    }
}

impl TableColumnSource<String, u64> for OperationColumnSource {
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<String, u64>> {
        self.inner.snapshot.load_full()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<u64>>,
    ) -> Result<TableColumnBinding<String, u64>, TableDataError> {
        self.inner.changes.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableColumnSnapshot<String, u64>> =
                self.inner.snapshot.load_full();
            snapshot
        })
    }

    fn request_resize(&self, request: ResizeRequest<u64>) -> IntentReceipt {
        let token = request.token;
        self.inner.resize_requests.lock().push(request);
        receipt(*self.inner.resize_behavior.lock(), token)
    }

    fn request_reorder(&self, request: ReorderRequest<u64>) -> IntentReceipt {
        let token = request.token;
        self.inner.reorder_requests.lock().push(request);
        receipt(*self.inner.reorder_behavior.lock(), token)
    }

    fn try_submit_measurements(
        &self,
        _measurements: ColumnMeasurementBatch<u64>,
    ) -> Result<(), TableDataError> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct OperationFixture {
    pub data: Arc<OperationDataSource>,
    pub columns: Arc<OperationColumnSource>,
}

impl OperationFixture {
    pub fn new(rows: u64, columns: u64) -> Self {
        Self {
            data: Arc::new(OperationDataSource::new(rows, columns)),
            columns: Arc::new(OperationColumnSource::new(columns)),
        }
    }

    pub fn harness(&self, size: Size, frozen: u64) -> Harness {
        self.harness_with_tokens(
            size,
            frozen,
            DeterministicIntentTokens::starting_at(NonZeroU64::new(1).unwrap()),
        )
    }

    pub fn harness_with_tokens(
        &self,
        size: Size,
        frozen: u64,
        tokens: DeterministicIntentTokens,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || {
                operation_table(
                    Arc::clone(&data),
                    Arc::clone(&columns),
                    frozen,
                    tokens.clone(),
                )
            })
    }

    pub fn replacement_harness(
        &self,
        replacement: &Self,
        use_replacement: Observable<bool>,
        size: Size,
    ) -> Harness {
        let first_data = Arc::clone(&self.data);
        let first_columns = Arc::clone(&self.columns);
        let replacement_data = Arc::clone(&replacement.data);
        let replacement_columns = Arc::clone(&replacement.columns);
        let tokens = DeterministicIntentTokens::starting_at(NonZeroU64::new(1).unwrap());
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let (data, columns) = if ctx.read(&use_replacement) {
                            (
                                Arc::clone(&replacement_data),
                                Arc::clone(&replacement_columns),
                            )
                        } else {
                            (Arc::clone(&first_data), Arc::clone(&first_columns))
                        };
                        operation_table(data, columns, 0, tokens.clone())
                    })
                }))
            })
    }

    pub fn conditional_harness(&self, show: Observable<bool>, size: Size, frozen: u64) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        let tokens = DeterministicIntentTokens::starting_at(NonZeroU64::new(1).unwrap());
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        if ctx.read(&show) {
                            operation_table(
                                Arc::clone(&data),
                                Arc::clone(&columns),
                                frozen,
                                tokens.clone(),
                            )
                        } else {
                            Box::new(Empty)
                        }
                    })
                }))
            })
    }

    pub fn dynamic_frozen_harness(&self, frozen: Observable<u64>, size: Size) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        let tokens = DeterministicIntentTokens::starting_at(NonZeroU64::new(1).unwrap());
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        operation_table(
                            Arc::clone(&data),
                            Arc::clone(&columns),
                            ctx.read(&frozen),
                            tokens.clone(),
                        )
                    })
                }))
            })
    }
}

fn operation_table(
    data: Arc<OperationDataSource>,
    columns: Arc<OperationColumnSource>,
    frozen: u64,
    tokens: DeterministicIntentTokens,
) -> Box<dyn AnyView> {
    let data: Arc<dyn TableDataSource<String, u64, u64>> = data;
    let columns: Arc<dyn TableColumnSource<String, u64>> = columns;
    Box::new(
        Table::new(data, columns)
            .frozen_columns(TableIndex::new(frozen))
            .physics(ScrollPhysics::disabled())
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .with_intent_tokens(tokens),
    )
}

fn next_sequence(sequence: &ParkingMutex<u64>, domain: &str) -> u64 {
    let mut sequence = sequence.lock();
    *sequence = sequence
        .checked_add(1)
        .unwrap_or_else(|| panic!("controlled {domain} sequence exhausted"));
    *sequence
}
