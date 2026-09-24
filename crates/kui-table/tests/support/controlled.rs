use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use kui::composites::{AxisExtents, TableIndex};
use kui_table::{
    ChangedColumns, ColumnCapabilities, ColumnChangeKind, ColumnChangeSet, ColumnLayoutSnapshot,
    ColumnLayoutSummary, ColumnMeasurementBatch, ColumnMetricDamage, ColumnRevisions, ColumnWidth,
    CommittedDataState, DataChangeKind, DataChangeSet, DataRevisions, IntentReceipt, IntentToken,
    ReorderRequest, ResizeRequest, SortRequest, TableChangeListener, TableChangeSet,
    TableColumnBinding, TableColumnDescriptor, TableColumnSnapshot, TableColumnSource,
    TableDataBinding, TableDataError, TableDataSnapshot, TableDataSource, TableDemandLease,
    TableDemandReceiver, TableDemandRetentionPolicy, TableErrorKind, TableLoadState,
    TableRetryRequest, TableSourceBinding, TableSubscription, TableViewportDemand,
    table_demand_channel,
};
use parking_lot::Mutex as ParkingMutex;
use rustc_hash::FxHashMap;
use smallvec::smallvec;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TestRowKey(u64);

impl TestRowKey {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TestColumnKey(u64);

impl TestColumnKey {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestCell(Arc<str>);

impl TestCell {
    pub(crate) fn new(value: impl Into<Arc<str>>) -> Self {
        Self(value.into())
    }
}

impl fmt::Display for TestCell {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

struct ListenerState<Change> {
    next_id: u64,
    listeners: HashMap<u64, TableChangeListener<Change>>,
}

pub(super) struct ListenerHub<Change> {
    state: Arc<Mutex<ListenerState<Change>>>,
}

impl<Change> Clone for ListenerHub<Change> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<Change> Default for ListenerHub<Change> {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(ListenerState {
                next_id: 1,
                listeners: HashMap::new(),
            })),
        }
    }
}

impl<Change> ListenerHub<Change>
where
    Change: Clone + Send + Sync + 'static,
{
    pub(super) fn subscribe_and_snapshot<Snapshot: ?Sized>(
        &self,
        listener: TableChangeListener<Change>,
        snapshot: impl FnOnce() -> Arc<Snapshot>,
    ) -> Result<TableSourceBinding<Snapshot>, TableDataError> {
        let state = Arc::clone(&self.state);
        let (snapshot, id) = {
            let mut state = state.lock().expect("listener registry poisoned");
            let snapshot = snapshot();
            let id = state.next_id;
            state.next_id = id
                .checked_add(1)
                .ok_or_else(|| TableDataError::invalid("test listener sequence exhausted"))?;
            state.listeners.insert(id, listener);
            (snapshot, id)
        };
        let weak = Arc::downgrade(&state);
        Ok(TableSourceBinding::new(
            snapshot,
            TableSubscription::new(move || {
                if let Some(state) = weak.upgrade() {
                    state
                        .lock()
                        .expect("listener registry poisoned")
                        .listeners
                        .remove(&id);
                }
            }),
        ))
    }

    pub(super) fn publish(&self, change: Change) {
        for listener in self.listeners() {
            listener(change.clone());
        }
    }

    fn listeners(&self) -> Vec<TableChangeListener<Change>> {
        self.state
            .lock()
            .expect("listener registry poisoned")
            .listeners
            .values()
            .cloned()
            .collect()
    }

    fn subscription_count(&self) -> usize {
        self.state
            .lock()
            .expect("listener registry poisoned")
            .listeners
            .len()
    }
}

#[derive(Clone)]
struct SparseDataSnapshot {
    rows: TableIndex,
    columns: TableIndex,
    revisions: DataRevisions,
    demand_generation: u64,
    default_cell: TestCell,
    row_states: Arc<FxHashMap<u64, TableLoadState<TestRowKey>>>,
    cell_states: Arc<FxHashMap<(u64, u64), TableLoadState<TestCell>>>,
    changed_cells: Arc<FxHashMap<(u64, u64), TestCell>>,
    committed: CommittedDataState<TestColumnKey>,
}

impl TableDataSnapshot<TestCell, TestRowKey, TestColumnKey> for SparseDataSnapshot {
    fn revisions(&self) -> DataRevisions {
        self.revisions
    }

    fn demand_generation(&self) -> u64 {
        self.demand_generation
    }

    fn row_count(&self) -> TableIndex {
        self.rows
    }

    fn row_key(&self, row: TableIndex) -> TableLoadState<TestRowKey> {
        if row >= self.rows {
            return TableLoadState::Empty;
        }
        self.row_states
            .get(&row.get())
            .cloned()
            .unwrap_or_else(|| TableLoadState::Ready(TestRowKey::new(row.get())))
    }

    fn cell(
        &self,
        row: TableIndex,
        display_column: TableIndex,
        column: &TestColumnKey,
    ) -> TableLoadState<&TestCell> {
        if row >= self.rows || display_column >= self.columns {
            return TableLoadState::Empty;
        }
        if let Some(state) = self.cell_states.get(&(row.get(), column.get())) {
            return match state {
                TableLoadState::Loading => TableLoadState::Loading,
                TableLoadState::Ready(value) => TableLoadState::Ready(value),
                TableLoadState::Stale(value) => TableLoadState::Stale(value),
                TableLoadState::Empty => TableLoadState::Empty,
                TableLoadState::Error(error) => TableLoadState::Error(error.clone()),
            };
        }
        TableLoadState::Ready(
            self.changed_cells
                .get(&(row.get(), column.get()))
                .unwrap_or(&self.default_cell),
        )
    }

    fn committed_state(&self) -> &CommittedDataState<TestColumnKey> {
        &self.committed
    }
}

struct SparseDataInner {
    snapshot: ArcSwap<SparseDataSnapshot>,
    mutation: ParkingMutex<()>,
    sequence: AtomicU64,
    listeners: ListenerHub<TableChangeSet<TestColumnKey>>,
    demand_receivers: ParkingMutex<Vec<TableDemandReceiver<TestColumnKey>>>,
    retry_requests: ParkingMutex<Vec<TableRetryRequest<TestColumnKey>>>,
    publish_after_capture: ParkingMutex<Option<(TableIndex, TableIndex, TestCell)>>,
    publish_after_bind_capture: ParkingMutex<Option<(TableIndex, TableIndex, TestCell)>>,
}

#[derive(Clone)]
pub struct SparseDataSource {
    inner: Arc<SparseDataInner>,
}

impl SparseDataSource {
    pub fn new(rows: u64, columns: u64) -> Self {
        Self {
            inner: Arc::new(SparseDataInner {
                snapshot: ArcSwap::from_pointee(SparseDataSnapshot {
                    rows: TableIndex::new(rows),
                    columns: TableIndex::new(columns),
                    revisions: DataRevisions::default(),
                    demand_generation: 0,
                    default_cell: TestCell::new("cell"),
                    row_states: Arc::new(FxHashMap::default()),
                    cell_states: Arc::new(FxHashMap::default()),
                    changed_cells: Arc::new(FxHashMap::default()),
                    committed: CommittedDataState::default(),
                }),
                mutation: ParkingMutex::new(()),
                sequence: AtomicU64::new(0),
                listeners: ListenerHub::default(),
                demand_receivers: ParkingMutex::new(Vec::new()),
                retry_requests: ParkingMutex::new(Vec::new()),
                publish_after_capture: ParkingMutex::new(None),
                publish_after_bind_capture: ParkingMutex::new(None),
            }),
        }
    }

    pub fn publish_cell(&self, row: TableIndex, column: TableIndex, value: &str) {
        self.prepare_cell_publication(row, column, value).dispatch();
    }

    pub fn set_row_state(&self, row: TableIndex, state: TableLoadState<TestRowKey>) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        assert!(row < old.rows, "configured row must exist");
        let mut row_states = (*old.row_states).clone();
        if state == TableLoadState::Ready(TestRowKey::new(row.get())) {
            row_states.remove(&row.get());
        } else {
            row_states.insert(row.get(), state);
        }
        self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
            row_states: Arc::new(row_states),
            ..(*old).clone()
        }));
    }

    pub fn set_cell_state(
        &self,
        row: TableIndex,
        column: TableIndex,
        state: TableLoadState<TestCell>,
    ) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        assert!(row < old.rows, "configured row must exist");
        assert!(column < old.columns, "configured column must exist");
        let mut cell_states = (*old.cell_states).clone();
        cell_states.insert((row.get(), column.get()), state);
        self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
            cell_states: Arc::new(cell_states),
            ..(*old).clone()
        }));
    }

    pub fn publish_row_state(&self, row: TableIndex, state: TableLoadState<TestRowKey>) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        assert!(row < old.rows, "published row must exist");
        let mut row_states = (*old.row_states).clone();
        if state == TableLoadState::Ready(TestRowKey::new(row.get())) {
            row_states.remove(&row.get());
        } else {
            row_states.insert(row.get(), state);
        }
        let sequence = next(&self.inner.sequence, "data sequence");
        let revisions = DataRevisions {
            content: old
                .revisions
                .content
                .checked_add(1)
                .expect("data content revision exhausted"),
            ..old.revisions
        };
        self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
            revisions,
            row_states: Arc::new(row_states),
            ..(*old).clone()
        }));
        drop(_mutation);
        self.inner
            .listeners
            .publish(TableChangeSet::Data(DataChangeSet {
                sequence,
                revisions,
                kind: DataChangeKind::Rows(smallvec![
                    kui::composites::AxisRange::new(
                        row,
                        row.checked_add(1).expect("existing row has a successor"),
                    )
                    .expect("one-row range is valid")
                ]),
            }));
    }

    pub fn set_demand_generation(&self, demand_generation: u64) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
            demand_generation,
            ..(*old).clone()
        }));
    }

    pub fn publish_ordering(&self) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        let sequence = next(&self.inner.sequence, "data sequence");
        let revisions = DataRevisions {
            ordering: old
                .revisions
                .ordering
                .checked_add(1)
                .expect("data ordering revision exhausted"),
            ..old.revisions
        };
        let demand_generation = old
            .demand_generation
            .checked_add(1)
            .expect("data demand generation exhausted");
        self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
            revisions,
            demand_generation,
            ..(*old).clone()
        }));
        drop(_mutation);
        self.inner
            .listeners
            .publish(TableChangeSet::Data(DataChangeSet {
                sequence,
                revisions,
                kind: DataChangeKind::Ordering,
            }));
    }

    pub fn prepare_cell_publication(
        &self,
        row: TableIndex,
        column: TableIndex,
        value: &str,
    ) -> PendingDataPublication {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        assert!(
            row < old.rows && column < old.columns,
            "published cell must exist"
        );
        let mut changed_cells = (*old.changed_cells).clone();
        changed_cells.insert((row.get(), column.get()), TestCell::new(value));
        let sequence = next(&self.inner.sequence, "data sequence");
        let revisions = DataRevisions {
            content: old
                .revisions
                .content
                .checked_add(1)
                .expect("data content revision exhausted"),
            ..old.revisions
        };
        self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
            revisions,
            changed_cells: Arc::new(changed_cells),
            ..(*old).clone()
        }));
        drop(_mutation);
        let change = TableChangeSet::Data(DataChangeSet {
            sequence,
            revisions,
            kind: DataChangeKind::Cells {
                rows: smallvec![
                    kui::composites::AxisRange::new(
                        row,
                        row.checked_add(1).expect("existing row has a successor"),
                    )
                    .expect("one-row range is valid")
                ],
                columns: ChangedColumns::Keys(smallvec![TestColumnKey::new(column.get())]),
            },
        });
        PendingDataPublication {
            listeners: self.inner.listeners.listeners(),
            change,
        }
    }

    pub fn publish_cell_after_next_snapshot_capture(
        &self,
        row: TableIndex,
        column: TableIndex,
        value: &str,
    ) {
        let mut pending = self.inner.publish_after_capture.lock();
        assert!(
            pending.is_none(),
            "only one capture-race publication may be armed"
        );
        *pending = Some((row, column, TestCell::new(value)));
    }

    pub fn publish_cell_after_next_binding_snapshot_capture(
        &self,
        row: TableIndex,
        column: TableIndex,
        value: &str,
    ) {
        let mut pending = self.inner.publish_after_bind_capture.lock();
        assert!(
            pending.is_none(),
            "only one bind-time publication may be armed"
        );
        *pending = Some((row, column, TestCell::new(value)));
    }

    pub fn publish_many(
        &self,
        count: u64,
        mut kind: impl FnMut(u64) -> DataChangeKind<TestColumnKey>,
    ) {
        for _ in 0..count {
            let _mutation = self.inner.mutation.lock();
            let old = self.inner.snapshot.load_full();
            let sequence = next(&self.inner.sequence, "data sequence");
            let revisions = DataRevisions {
                content: old
                    .revisions
                    .content
                    .checked_add(1)
                    .expect("data content revision exhausted"),
                ..old.revisions
            };
            self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
                revisions,
                ..(*old).clone()
            }));
            drop(_mutation);
            self.inner
                .listeners
                .publish(TableChangeSet::Data(DataChangeSet {
                    sequence,
                    revisions,
                    kind: kind(sequence),
                }));
        }
    }

    pub fn publish_dimensions(&self, rows: u64, columns: u64) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        let sequence = next(&self.inner.sequence, "data sequence");
        let revisions = DataRevisions {
            content: old.revisions.content,
            ordering: old
                .revisions
                .ordering
                .checked_add(1)
                .expect("data ordering revision exhausted"),
            universe: old
                .revisions
                .universe
                .checked_add(1)
                .expect("data universe revision exhausted"),
        };
        let demand_generation = old
            .demand_generation
            .checked_add(1)
            .expect("data demand generation exhausted");
        self.inner.snapshot.store(Arc::new(SparseDataSnapshot {
            rows: TableIndex::new(rows),
            columns: TableIndex::new(columns),
            revisions,
            demand_generation,
            ..(*old).clone()
        }));
        drop(_mutation);
        self.inner
            .listeners
            .publish(TableChangeSet::Data(DataChangeSet {
                sequence,
                revisions,
                kind: DataChangeKind::Dimensions,
            }));
    }

    pub fn publish_column_change_on_data_stream(&self) {
        let sequence = next(&self.inner.sequence, "data sequence");
        self.inner
            .listeners
            .publish(TableChangeSet::Columns(ColumnChangeSet {
                sequence,
                revisions: ColumnRevisions::default(),
                kind: ColumnChangeKind::Reset,
                metric_damage: None,
            }));
    }

    pub fn subscription_count(&self) -> usize {
        self.inner.listeners.subscription_count()
    }

    pub fn active_demand_count(&self) -> usize {
        self.inner
            .demand_receivers
            .lock()
            .iter()
            .filter(|receiver| !receiver.is_released())
            .count()
    }

    pub fn last_demand(&self) -> Arc<TableViewportDemand<TestColumnKey>> {
        self.latest_demand()
            .expect("mounted table must publish viewport demand")
    }

    pub fn latest_demand(&self) -> Option<Arc<TableViewportDemand<TestColumnKey>>> {
        self.inner
            .demand_receivers
            .lock()
            .iter()
            .rev()
            .find_map(TableDemandReceiver::latest)
    }

    pub fn retry_requests(&self) -> Vec<TableRetryRequest<TestColumnKey>> {
        self.inner.retry_requests.lock().clone()
    }
}

impl TableDataSource<TestCell, TestRowKey, TestColumnKey> for SparseDataSource {
    fn snapshot(&self) -> Arc<dyn TableDataSnapshot<TestCell, TestRowKey, TestColumnKey>> {
        let captured = self.inner.snapshot.load_full();
        let publication = self.inner.publish_after_capture.lock().take();
        if let Some((row, column, value)) = publication {
            self.publish_cell(row, column, &value.0);
        }
        captured
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<TestColumnKey>>,
    ) -> Result<TableDataBinding<TestCell, TestRowKey, TestColumnKey>, TableDataError> {
        let mut publication = None;
        let binding = self.inner.listeners.subscribe_and_snapshot(listener, || {
            let captured: Arc<dyn TableDataSnapshot<TestCell, TestRowKey, TestColumnKey>> =
                self.inner.snapshot.load_full();
            publication = self.inner.publish_after_bind_capture.lock().take();
            captured
        })?;
        if let Some((row, column, value)) = publication {
            self.publish_cell(row, column, value.0.as_ref());
        }
        Ok(binding)
    }

    fn open_demand(&self) -> TableDemandLease<TestColumnKey> {
        let (lease, receiver) = table_demand_channel(TableDemandRetentionPolicy::Unbounded);
        let mut receivers = self.inner.demand_receivers.lock();
        receivers.retain(|receiver| !receiver.is_released());
        receivers.push(receiver);
        lease
    }

    fn request_sort(&self, request: SortRequest<TestColumnKey>) -> IntentReceipt {
        rejected(request.token, "controlled source does not sort")
    }

    fn refresh(&self, token: IntentToken) -> IntentReceipt {
        IntentReceipt::Accepted { token }
    }

    fn retry(&self, request: TableRetryRequest<TestColumnKey>) -> IntentReceipt {
        self.inner.retry_requests.lock().push(request.clone());
        IntentReceipt::Accepted {
            token: request.token,
        }
    }
}

pub struct PendingDataPublication {
    listeners: Vec<TableChangeListener<TableChangeSet<TestColumnKey>>>,
    change: TableChangeSet<TestColumnKey>,
}

impl PendingDataPublication {
    pub fn dispatch(self) {
        for listener in self.listeners {
            listener(self.change.clone());
        }
    }
}

#[derive(Clone)]
struct SparseColumnSnapshot {
    count: TableIndex,
    revisions: ColumnRevisions,
    metrics: kui::composites::AxisExtentSnapshot,
    column_keys: Arc<FxHashMap<u64, TableLoadState<TestColumnKey>>>,
    capabilities: ColumnCapabilities,
}

impl SparseColumnSnapshot {
    fn new(
        count: TableIndex,
        revisions: ColumnRevisions,
        capabilities: ColumnCapabilities,
    ) -> Self {
        Self {
            count,
            revisions,
            metrics: AxisExtents::uniform(count, 80.0)
                .expect("test column geometry is valid")
                .snapshot(),
            column_keys: Arc::new(FxHashMap::default()),
            capabilities,
        }
    }
}

impl TableColumnSnapshot<TestCell, TestColumnKey> for SparseColumnSnapshot {
    fn revisions(&self) -> ColumnRevisions {
        self.revisions
    }

    fn column_count(&self) -> TableIndex {
        self.count
    }

    fn column_key(&self, column: TableIndex) -> TableLoadState<TestColumnKey> {
        if column >= self.count {
            return TableLoadState::Empty;
        }
        self.column_keys
            .get(&column.get())
            .cloned()
            .unwrap_or_else(|| TableLoadState::Ready(TestColumnKey::new(column.get())))
    }

    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<TestCell, TestColumnKey>>> {
        if column >= self.count {
            return TableLoadState::Empty;
        }
        let key = TestColumnKey::new(column.get());
        TableLoadState::Ready(Arc::new(TableColumnDescriptor::text(
            key,
            format!("Column {}", column.get()),
            ColumnWidth::fixed(80.0).expect("test width is valid"),
            self.capabilities,
        )))
    }

    fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
        self.metrics.clone()
    }

    fn layout_summary(&self) -> ColumnLayoutSummary {
        ColumnLayoutSummary {
            fixed_and_min_total: self.count.get() as f64 * 80.0,
            ..ColumnLayoutSummary::default()
        }
    }

    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError> {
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
        _constraint_width: f64,
        _column: &TestColumnKey,
        _observed_index: TableIndex,
        _width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        Err(TableDataError::new(
            TableErrorKind::StaleIntent,
            "sparse test columns are immutable",
        ))
    }

    fn display_index_of(&self, key: &TestColumnKey) -> Option<TableIndex> {
        (key.get() < self.count.get()).then(|| TableIndex::new(key.get()))
    }
}

struct SparseColumnInner {
    snapshot: ArcSwap<SparseColumnSnapshot>,
    mutation: ParkingMutex<()>,
    sequence: AtomicU64,
    listeners: ListenerHub<TableChangeSet<TestColumnKey>>,
}

#[derive(Clone)]
pub struct SparseColumnSource {
    inner: Arc<SparseColumnInner>,
}

impl SparseColumnSource {
    pub fn new(columns: u64) -> Self {
        Self {
            inner: Arc::new(SparseColumnInner {
                snapshot: ArcSwap::from_pointee(SparseColumnSnapshot::new(
                    TableIndex::new(columns),
                    ColumnRevisions::default(),
                    ColumnCapabilities::default(),
                )),
                mutation: ParkingMutex::new(()),
                sequence: AtomicU64::new(0),
                listeners: ListenerHub::default(),
            }),
        }
    }

    pub fn publish_dimensions(&self, columns: u64) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        let sequence = next(&self.inner.sequence, "column sequence");
        let revisions = ColumnRevisions {
            content: old.revisions.content,
            order: old
                .revisions
                .order
                .checked_add(1)
                .expect("column order revision exhausted"),
            schema: old
                .revisions
                .schema
                .checked_add(1)
                .expect("column schema revision exhausted"),
            metrics: old
                .revisions
                .metrics
                .checked_add(1)
                .expect("column metric revision exhausted"),
        };
        self.inner
            .snapshot
            .store(Arc::new(SparseColumnSnapshot::new(
                TableIndex::new(columns),
                revisions,
                old.capabilities,
            )));
        drop(_mutation);
        self.inner
            .listeners
            .publish(TableChangeSet::Columns(ColumnChangeSet {
                sequence,
                revisions,
                kind: ColumnChangeKind::Dimensions,
                metric_damage: Some(ColumnMetricDamage::All),
            }));
    }

    pub fn set_column_key(&self, column: TableIndex, state: TableLoadState<TestColumnKey>) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        assert!(column < old.count, "configured column must exist");
        let mut column_keys = (*old.column_keys).clone();
        if state == TableLoadState::Ready(TestColumnKey::new(column.get())) {
            column_keys.remove(&column.get());
        } else {
            column_keys.insert(column.get(), state);
        }
        self.inner.snapshot.store(Arc::new(SparseColumnSnapshot {
            column_keys: Arc::new(column_keys),
            ..(*old).clone()
        }));
    }

    pub fn set_capabilities(&self, capabilities: ColumnCapabilities) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        self.inner.snapshot.store(Arc::new(SparseColumnSnapshot {
            capabilities,
            ..(*old).clone()
        }));
    }

    pub fn publish_schema(&self) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        let sequence = next(&self.inner.sequence, "column sequence");
        let revisions = ColumnRevisions {
            schema: old
                .revisions
                .schema
                .checked_add(1)
                .expect("column schema revision exhausted"),
            ..old.revisions
        };
        self.inner.snapshot.store(Arc::new(SparseColumnSnapshot {
            revisions,
            ..(*old).clone()
        }));
        drop(_mutation);
        self.inner
            .listeners
            .publish(TableChangeSet::Columns(ColumnChangeSet {
                sequence,
                revisions,
                kind: ColumnChangeKind::Schema,
                metric_damage: None,
            }));
    }

    pub fn publish_descriptor_content(&self, column: TableIndex) {
        let _mutation = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        assert!(column < old.count, "published column must exist");
        let sequence = next(&self.inner.sequence, "column sequence");
        let revisions = ColumnRevisions {
            content: old
                .revisions
                .content
                .checked_add(1)
                .expect("column content revision exhausted"),
            ..old.revisions
        };
        self.inner.snapshot.store(Arc::new(SparseColumnSnapshot {
            revisions,
            ..(*old).clone()
        }));
        drop(_mutation);
        self.inner
            .listeners
            .publish(TableChangeSet::Columns(ColumnChangeSet {
                sequence,
                revisions,
                kind: ColumnChangeKind::Descriptors(smallvec![
                    kui::composites::AxisRange::new(
                        column,
                        column
                            .checked_add(1)
                            .expect("existing column has a successor"),
                    )
                    .expect("one-column range is valid")
                ]),
                metric_damage: None,
            }));
    }

    pub fn publish_data_change_on_column_stream(&self) {
        let sequence = next(&self.inner.sequence, "column sequence");
        self.inner
            .listeners
            .publish(TableChangeSet::Data(DataChangeSet {
                sequence,
                revisions: DataRevisions::default(),
                kind: DataChangeKind::Reset,
            }));
    }

    pub fn subscription_count(&self) -> usize {
        self.inner.listeners.subscription_count()
    }
}

impl TableColumnSource<TestCell, TestColumnKey> for SparseColumnSource {
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<TestCell, TestColumnKey>> {
        self.inner.snapshot.load_full()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<TestColumnKey>>,
    ) -> Result<TableColumnBinding<TestCell, TestColumnKey>, TableDataError> {
        self.inner.listeners.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableColumnSnapshot<TestCell, TestColumnKey>> =
                self.inner.snapshot.load_full();
            snapshot
        })
    }

    fn request_resize(&self, request: ResizeRequest<TestColumnKey>) -> IntentReceipt {
        rejected(request.token, "controlled source does not resize")
    }

    fn request_reorder(&self, request: ReorderRequest<TestColumnKey>) -> IntentReceipt {
        rejected(request.token, "controlled source does not reorder")
    }

    fn try_submit_measurements(
        &self,
        _measurements: ColumnMeasurementBatch<TestColumnKey>,
    ) -> Result<(), TableDataError> {
        Ok(())
    }
}

fn next(sequence: &AtomicU64, label: &str) -> u64 {
    sequence
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            value.checked_add(1)
        })
        .unwrap_or_else(|_| panic!("{label} exhausted"))
        + 1
}

fn rejected(token: IntentToken, message: &str) -> IntentReceipt {
    IntentReceipt::Rejected {
        token,
        error: TableDataError::invalid(message),
    }
}
