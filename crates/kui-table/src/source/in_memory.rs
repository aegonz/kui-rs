use std::cmp::Ordering as CmpOrdering;
use std::num::NonZeroU64;
#[cfg(feature = "test-introspection")]
use std::num::NonZeroUsize;
#[cfg(feature = "test-introspection")]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use arc_swap::{ArcSwap, ArcSwapOption};
use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use kui::RuntimeContext;
use kui::composites::{AxisExtentProvider, AxisExtents, AxisGeometryError, AxisRange, TableIndex};
#[cfg(feature = "test-introspection")]
use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
#[cfg(feature = "test-introspection")]
use tokio::sync::Notify;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::change::{ChangeBroadcaster, validate_stable_keys};
use super::column::{ColumnWidthKind, canonical_column_extent};
use super::column_index::{ColumnIndex, ColumnPolicy, SlotId, SolvedColumnLayout};
use super::slot_map::SlotMap;
use super::{
    ColumnChangeKind, ColumnChangeSet, ColumnLayoutBlockSummary, ColumnLayoutSnapshot,
    ColumnLayoutSummary, ColumnMeasurement, ColumnMeasurementBatch, ColumnMetricDamage,
    ColumnRevisions, ColumnWidth, CommittedDataState, CommittedPage, CommittedSort, DataChangeKind,
    DataChangeSet, DataRevisions, IntentReceipt, IntentToken, ReorderRequest, ResizeRequest,
    SortDescriptor, SortDirection, SortRequest, TableChangeListener, TableChangeSet,
    TableColumnBinding, TableColumnDescriptor, TableColumnSnapshot, TableColumnSource,
    TableDataBinding, TableDataError, TableDataSnapshot, TableDataSource, TableDemandLease,
    TableDemandRetentionPolicy, TableErrorKind, TableKey, TableLoadState, TableRetryRequest,
    table_demand_channel,
};
#[cfg(feature = "test-introspection")]
use super::{TableDemandReceiver, TableViewportDemand};

pub type InMemoryComparator<CellInput> =
    Arc<dyn Fn(&CellInput, &CellInput) -> CmpOrdering + Send + Sync>;
pub type InMemoryFilter<CellInput> = Arc<dyn Fn(&CellInput) -> bool + Send + Sync>;
pub type InMemoryRowKey<CellInput, RowKey> = Arc<dyn Fn(&CellInput) -> RowKey + Send + Sync>;

const MAX_PUBLISHED_COLUMN_DETAILS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageRequest {
    pub token: IntentToken,
    pub index: u64,
    pub size: NonZeroU64,
}

fn checked_next(value: u64, label: &str) -> Result<u64, TableDataError> {
    value
        .checked_add(1)
        .ok_or_else(|| TableDataError::invalid(format!("{label} exhausted")))
}

fn metric_damage_from_keys<ColumnKey: TableKey>(
    keys: impl IntoIterator<Item = ColumnKey>,
) -> Option<ColumnMetricDamage<ColumnKey>> {
    let mut detailed = smallvec::SmallVec::<[ColumnKey; 4]>::new();
    for key in keys {
        if detailed.contains(&key) {
            continue;
        }
        if detailed.len() == MAX_PUBLISHED_COLUMN_DETAILS {
            return Some(ColumnMetricDamage::All);
        }
        detailed.push(key);
    }
    (!detailed.is_empty()).then_some(ColumnMetricDamage::Keys(detailed))
}

fn table_index_len(len: usize) -> Result<TableIndex, TableDataError> {
    u64::try_from(len)
        .map(TableIndex::new)
        .map_err(|_| TableDataError::invalid("materialized source exceeds the u64 index domain"))
}

fn index_unique_row_keys<RowKey: TableKey>(
    keys: &[RowKey],
    error_message: &'static str,
) -> Result<Arc<FxHashMap<RowKey, usize>>, TableDataError> {
    let mut index = FxHashMap::default();
    index.reserve(keys.len());
    for (storage, key) in keys.iter().cloned().enumerate() {
        if index.insert(key, storage).is_some() {
            return Err(TableDataError::invalid(error_message));
        }
    }
    Ok(Arc::new(index))
}

fn rejection(token: IntentToken, error: TableDataError) -> IntentReceipt {
    IntentReceipt::Rejected { token, error }
}

#[cfg(feature = "test-introspection")]
#[derive(Clone)]
pub struct InMemoryWorkerProbe {
    in_flight: Arc<AtomicUsize>,
    changed: Arc<Notify>,
}

#[cfg(feature = "test-introspection")]
impl InMemoryWorkerProbe {
    pub fn in_flight_task_count(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    pub async fn wait_until_in_flight(&self, target: usize) {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.in_flight_task_count() == target {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(feature = "test-introspection")]
struct WorkerDequeueGate {
    paused: AtomicBool,
    changed: Notify,
}

#[cfg(feature = "test-introspection")]
impl WorkerDequeueGate {
    fn new(paused: bool) -> Self {
        Self {
            paused: AtomicBool::new(paused),
            changed: Notify::new(),
        }
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::Release);
        self.changed.notify_waiters();
    }

    async fn wait(&self, cancellation: &CancellationToken) -> bool {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self.paused.load(Ordering::Acquire) {
                return true;
            }
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return false,
                () = changed.as_mut() => {}
            }
        }
    }
}

#[cfg(feature = "test-introspection")]
struct WorkerCountGuard {
    in_flight: Arc<AtomicUsize>,
    changed: Arc<Notify>,
}

#[cfg(feature = "test-introspection")]
impl Drop for WorkerCountGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        self.changed.notify_waiters();
    }
}

#[cfg(feature = "test-introspection")]
fn begin_worker(
    in_flight: &Arc<AtomicUsize>,
    changed: &Arc<Notify>,
) -> Result<WorkerCountGuard, TableDataError> {
    in_flight
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            count.checked_add(1)
        })
        .map_err(|_| TableDataError::invalid("worker task counter exhausted"))?;
    changed.notify_waiters();
    Ok(WorkerCountGuard {
        in_flight: Arc::clone(in_flight),
        changed: Arc::clone(changed),
    })
}

#[cfg(not(feature = "test-introspection"))]
struct WorkerCountGuard;

#[cfg(not(feature = "test-introspection"))]
fn begin_worker() -> WorkerCountGuard {
    WorkerCountGuard
}

pub struct InMemoryDataSnapshot<
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
> {
    values: Arc<[CellInput]>,
    keys: Arc<[RowKey]>,
    key_to_storage: Arc<FxHashMap<RowKey, usize>>,
    display: Arc<[usize]>,
    query_display: Arc<[usize]>,
    revisions: DataRevisions,
    demand_generation: u64,
    committed: CommittedDataState<ColumnKey>,
    query: QueryConfig<CellInput, ColumnKey>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    /// Resolves a resident row by stable key without scanning display order.
    pub fn row_for_key(&self, key: &RowKey) -> Option<&CellInput> {
        self.key_to_storage
            .get(key)
            .and_then(|&storage| self.values.get(storage))
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    TableDataSnapshot<CellInput, RowKey, ColumnKey>
    for InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    fn revisions(&self) -> DataRevisions {
        self.revisions
    }

    fn demand_generation(&self) -> u64 {
        self.demand_generation
    }

    fn row_count(&self) -> TableIndex {
        TableIndex::new(u64::try_from(self.display.len()).expect("validated row count"))
    }

    fn row_key(&self, row: TableIndex) -> TableLoadState<RowKey> {
        let Ok(display) = usize::try_from(row.get()) else {
            return TableLoadState::Empty;
        };
        let Some(&storage) = self.display.get(display) else {
            return TableLoadState::Empty;
        };
        self.keys
            .get(storage)
            .cloned()
            .map_or(TableLoadState::Empty, TableLoadState::Ready)
    }

    fn cell(
        &self,
        row: TableIndex,
        _display_column: TableIndex,
        _column: &ColumnKey,
    ) -> TableLoadState<&CellInput> {
        let Ok(display) = usize::try_from(row.get()) else {
            return TableLoadState::Empty;
        };
        let Some(&storage) = self.display.get(display) else {
            return TableLoadState::Empty;
        };
        self.values
            .get(storage)
            .map_or(TableLoadState::Empty, TableLoadState::Ready)
    }

    fn committed_state(&self) -> &CommittedDataState<ColumnKey> {
        &self.committed
    }
}

#[cfg(feature = "test-introspection")]
impl<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>
    InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>
{
    pub fn retains_rows(&self, rows: &Arc<[CellInput]>) -> bool {
        Arc::ptr_eq(&self.values, rows)
    }
}

struct QueryConfig<CellInput, ColumnKey> {
    sort: Arc<[SortDescriptor<ColumnKey>]>,
    filter: Option<InMemoryFilter<CellInput>>,
    page: Option<PageRequest>,
}

impl<CellInput, ColumnKey> Clone for QueryConfig<CellInput, ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            sort: Arc::clone(&self.sort),
            filter: self.filter.clone(),
            page: self.page,
        }
    }
}

impl<CellInput, ColumnKey> Default for QueryConfig<CellInput, ColumnKey> {
    fn default() -> Self {
        Self {
            sort: Arc::from([]),
            filter: None,
            page: None,
        }
    }
}

#[derive(Clone, Copy)]
enum QueryKind {
    Sort,
    Filter,
    Page,
}

#[cfg(feature = "test-introspection")]
struct OperationRecord {
    serial: u64,
    receipt: IntentReceipt,
    completion: Arc<CompletionSignal>,
}

#[cfg(feature = "test-introspection")]
struct CompletionSignal {
    completed: AtomicBool,
    changed: Notify,
}

#[cfg(feature = "test-introspection")]
impl CompletionSignal {
    fn new() -> Self {
        Self {
            completed: AtomicBool::new(false),
            changed: Notify::new(),
        }
    }

    fn complete(&self) {
        self.completed.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }

    fn is_complete(&self) -> bool {
        self.completed.load(Ordering::Acquire)
    }

    async fn wait(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_complete() {
                return;
            }
            changed.await;
        }
    }
}

struct OperationState {
    next_serial: u64,
    latest: Option<(IntentToken, u64)>,
    #[cfg(feature = "test-introspection")]
    records: LruCache<IntentToken, OperationRecord>,
    #[cfg(feature = "test-introspection")]
    deferred: FxHashMap<IntentToken, Arc<CompletionGate>>,
}

#[cfg(feature = "test-introspection")]
struct CompletionGate {
    released: AtomicBool,
    changed: Notify,
}

#[cfg(feature = "test-introspection")]
impl CompletionGate {
    fn new() -> Self {
        Self {
            released: AtomicBool::new(false),
            changed: Notify::new(),
        }
    }

    fn release(&self) {
        self.released.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }

    async fn wait(&self, cancellation: &CancellationToken) -> bool {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.released.load(Ordering::Acquire) {
                return true;
            }
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return false,
                () = changed.as_mut() => {}
            }
        }
    }
}

impl Default for OperationState {
    fn default() -> Self {
        Self {
            next_serial: 1,
            latest: None,
            #[cfg(feature = "test-introspection")]
            records: LruCache::new(NonZeroUsize::new(256).expect("nonzero receipt capacity")),
            #[cfg(feature = "test-introspection")]
            deferred: FxHashMap::default(),
        }
    }
}

struct DataWork<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    token: IntentToken,
    serial: u64,
    base_snapshot: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    kind: QueryKind,
    config: QueryConfig<CellInput, ColumnKey>,
    values: Arc<[CellInput]>,
    keys: Arc<[RowKey]>,
    key_to_storage: Arc<FxHashMap<RowKey, usize>>,
    comparators: FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
    #[cfg(feature = "test-introspection")]
    defer: Option<Arc<CompletionGate>>,
}

struct DataInner<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    snapshot: ArcSwap<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    mutation: Mutex<()>,
    comparators: RwLock<FxHashMap<ColumnKey, InMemoryComparator<CellInput>>>,
    sequence: Mutex<u64>,
    changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    operations: Mutex<OperationState>,
    work_tx: mpsc::Sender<DataWork<CellInput, RowKey, ColumnKey>>,
    cancellation: CancellationToken,
    row_key: Option<InMemoryRowKey<CellInput, RowKey>>,
    #[cfg(feature = "test-introspection")]
    last_demand: Mutex<Option<TableDemandReceiver<ColumnKey>>>,
    #[cfg(feature = "test-introspection")]
    worker_count: Arc<AtomicUsize>,
    #[cfg(feature = "test-introspection")]
    worker_changed: Arc<Notify>,
    #[cfg(feature = "test-introspection")]
    worker_dequeue: Arc<WorkerDequeueGate>,
}

impl<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> Drop
    for DataInner<CellInput, RowKey, ColumnKey>
{
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub struct InMemoryTableDataSource<
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey = (),
> {
    inner: Arc<DataInner<CellInput, RowKey, ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> Clone
    for InMemoryTableDataSource<CellInput, RowKey, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

pub struct InMemoryTableControls<
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
> {
    inner: Arc<DataInner<CellInput, RowKey, ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> Clone
    for InMemoryTableControls<CellInput, RowKey, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    InMemoryTableDataSource<CellInput, RowKey, ColumnKey>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    pub fn new(
        runtime: RuntimeContext,
        rows: Vec<(RowKey, CellInput)>,
    ) -> Result<Self, TableDataError> {
        let (keys, values): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        Self::construct(runtime, values.into(), keys.into(), None, false)
    }

    #[cfg(feature = "test-introspection")]
    pub fn new_with_paused_worker(
        runtime: RuntimeContext,
        rows: Vec<(RowKey, CellInput)>,
    ) -> Result<Self, TableDataError> {
        let (keys, values): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        Self::construct(runtime, values.into(), keys.into(), None, true)
    }

    pub fn from_rows(
        runtime: RuntimeContext,
        rows: Arc<[CellInput]>,
        row_key: InMemoryRowKey<CellInput, RowKey>,
    ) -> Result<Self, TableDataError> {
        let keys: Arc<[RowKey]> = rows
            .iter()
            .map(|row| row_key(row))
            .collect::<Vec<_>>()
            .into();
        Self::construct(runtime, rows, keys, Some(row_key), false)
    }

    fn construct(
        runtime: RuntimeContext,
        values: Arc<[CellInput]>,
        keys: Arc<[RowKey]>,
        row_key: Option<InMemoryRowKey<CellInput, RowKey>>,
        worker_starts_paused: bool,
    ) -> Result<Self, TableDataError> {
        if values.len() != keys.len() {
            return Err(TableDataError::invalid(
                "in-memory rows require one unique stable key per value",
            ));
        }
        let key_to_storage = index_unique_row_keys(
            &keys,
            "in-memory rows require one unique stable key per value",
        )?;
        table_index_len(values.len())?;
        let display: Arc<[usize]> = (0..values.len()).collect::<Vec<_>>().into();
        let snapshot = Arc::new(InMemoryDataSnapshot {
            values,
            keys,
            key_to_storage,
            query_display: Arc::clone(&display),
            display,
            revisions: DataRevisions::default(),
            demand_generation: 0,
            committed: CommittedDataState::default(),
            query: QueryConfig::default(),
        });
        let (work_tx, work_rx) = mpsc::channel(32);
        let cancellation = runtime.child_token();
        #[cfg(feature = "test-introspection")]
        let worker_count = Arc::new(AtomicUsize::new(0));
        #[cfg(feature = "test-introspection")]
        let worker_changed = Arc::new(Notify::new());
        #[cfg(feature = "test-introspection")]
        let worker_guard = begin_worker(&worker_count, &worker_changed)?;
        #[cfg(not(feature = "test-introspection"))]
        let worker_guard = begin_worker();
        #[cfg(feature = "test-introspection")]
        let worker_dequeue = Arc::new(WorkerDequeueGate::new(worker_starts_paused));
        #[cfg(not(feature = "test-introspection"))]
        let _ = worker_starts_paused;
        let inner = Arc::new(DataInner {
            snapshot: ArcSwap::from(snapshot),
            mutation: Mutex::new(()),
            comparators: RwLock::new(FxHashMap::default()),
            sequence: Mutex::new(0),
            changes: ChangeBroadcaster::default(),
            operations: Mutex::new(OperationState::default()),
            work_tx,
            cancellation: cancellation.clone(),
            row_key,
            #[cfg(feature = "test-introspection")]
            last_demand: Mutex::new(None),
            #[cfg(feature = "test-introspection")]
            worker_count: Arc::clone(&worker_count),
            #[cfg(feature = "test-introspection")]
            worker_changed: Arc::clone(&worker_changed),
            #[cfg(feature = "test-introspection")]
            worker_dequeue: Arc::clone(&worker_dequeue),
        });
        let weak = Arc::downgrade(&inner);
        #[cfg(feature = "test-introspection")]
        runtime.spawn(data_worker(
            weak,
            work_rx,
            cancellation,
            worker_guard,
            worker_dequeue,
        ));
        #[cfg(not(feature = "test-introspection"))]
        runtime.spawn(data_worker(weak, work_rx, cancellation, worker_guard));
        Ok(Self { inner })
    }

    pub fn snapshot(&self) -> Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>> {
        self.inner.snapshot.load_full()
    }

    pub fn replace(&self, rows: Vec<(RowKey, CellInput)>) -> Result<(), TableDataError> {
        let (keys, values): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        self.replace_parts(values.into(), keys.into())
    }

    pub fn replace_rows(&self, rows: Arc<[CellInput]>) -> Result<(), TableDataError> {
        let Some(row_key) = self.inner.row_key.as_ref() else {
            return Err(TableDataError::invalid(
                "replace_rows requires a source constructed with from_rows",
            ));
        };
        let keys = rows
            .iter()
            .map(|row| row_key(row))
            .collect::<Vec<_>>()
            .into();
        self.replace_parts(rows, keys)
    }

    fn replace_parts(
        &self,
        values: Arc<[CellInput]>,
        keys: Arc<[RowKey]>,
    ) -> Result<(), TableDataError> {
        if values.len() != keys.len() {
            return Err(TableDataError::invalid(
                "replacement rows require one unique stable key per value",
            ));
        }
        let key_to_storage = index_unique_row_keys(
            &keys,
            "replacement rows require one unique stable key per value",
        )?;
        table_index_len(values.len())?;
        loop {
            let old = self.inner.snapshot.load_full();
            let comparators = comparators_for(&old.query, &self.inner.comparators)?;
            let Some(prepared) = prepare_replacement(
                &old,
                Arc::clone(&values),
                Arc::clone(&keys),
                Arc::clone(&key_to_storage),
                &comparators,
            )?
            else {
                return Ok(());
            };

            let mutation_guard = self.inner.mutation.lock();
            let current = self.inner.snapshot.load_full();
            if !Arc::ptr_eq(&current, &old) {
                drop(mutation_guard);
                continue;
            }
            let mut sequence = self.inner.sequence.lock();
            let next_sequence = checked_next(*sequence, "data change sequence")?;
            self.inner.snapshot.store(prepared.snapshot);
            *sequence = next_sequence;
            drop(sequence);
            self.inner.changes.publish_after_unlock(
                TableChangeSet::Data(DataChangeSet {
                    sequence: next_sequence,
                    revisions: prepared.revisions,
                    kind: prepared.kind,
                }),
                mutation_guard,
            );
            return Ok(());
        }
    }

    pub fn controls(&self) -> InMemoryTableControls<CellInput, RowKey, ColumnKey> {
        InMemoryTableControls {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn register_comparator(
        &self,
        key: ColumnKey,
        comparator: InMemoryComparator<CellInput>,
    ) -> Result<(), TableDataError> {
        let mut comparators = self.inner.comparators.write();
        if comparators.contains_key(&key) {
            return Err(TableDataError::invalid(
                "a comparator is already registered for this stable column key",
            ));
        }
        comparators.insert(key, comparator);
        Ok(())
    }

    fn enqueue_query(
        &self,
        token: IntentToken,
        kind: QueryKind,
        update: impl FnOnce(&mut QueryConfig<CellInput, ColumnKey>),
    ) -> IntentReceipt {
        let mutation_guard = self.inner.mutation.lock();
        let snapshot = self.inner.snapshot.load_full();
        let mut config = snapshot.query.clone();
        update(&mut config);
        let synchronous_noop =
            matches!(kind, QueryKind::Page) && same_page_request(snapshot.query.page, config.page);
        let comparators = if synchronous_noop {
            None
        } else {
            match comparators_for(&config, &self.inner.comparators) {
                Ok(comparators) => Some(comparators),
                Err(error) => return rejection(token, error),
            }
        };
        if !synchronous_noop
            && checked_next(snapshot.demand_generation, "data demand generation").is_err()
        {
            return rejection(
                token,
                TableDataError::invalid("data demand generation exhausted"),
            );
        }
        let mut operations = self.inner.operations.lock();
        if operations
            .latest
            .is_some_and(|(pending, _)| pending == token)
        {
            return rejection(
                token,
                TableDataError::invalid("intent token is already pending"),
            );
        }
        let serial = operations.next_serial;
        let Some(next_serial) = serial.checked_add(1) else {
            return rejection(
                token,
                TableDataError::invalid("source operation sequence exhausted"),
            );
        };
        if synchronous_noop {
            #[cfg(feature = "test-introspection")]
            if let Some((older, _)) = operations.latest
                && let Some(record) = operations.records.get_mut(&older)
            {
                record.receipt = IntentReceipt::Superseded {
                    token: older,
                    by: token,
                };
                record.completion.complete();
            }
            operations.next_serial = next_serial;
            operations.latest = None;
            #[cfg(feature = "test-introspection")]
            {
                let completion = Arc::new(CompletionSignal::new());
                completion.complete();
                operations.records.put(
                    token,
                    OperationRecord {
                        serial,
                        receipt: IntentReceipt::Accepted { token },
                        completion,
                    },
                );
            }
            return IntentReceipt::Accepted { token };
        }
        #[cfg(feature = "test-introspection")]
        let defer = operations.deferred.get(&token).cloned();
        let work = DataWork {
            token,
            serial,
            base_snapshot: Arc::clone(&snapshot),
            kind,
            config,
            values: Arc::clone(&snapshot.values),
            keys: Arc::clone(&snapshot.keys),
            key_to_storage: Arc::clone(&snapshot.key_to_storage),
            comparators: comparators.expect("non-noop query captured comparators"),
            #[cfg(feature = "test-introspection")]
            defer,
        };
        if let Err(send_error) = self.inner.work_tx.try_send(work) {
            let error = match send_error {
                mpsc::error::TrySendError::Full(_) => {
                    TableDataError::retryable("in-memory source worker mailbox is saturated")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    TableDataError::invalid("in-memory source worker is closed")
                }
            };
            return rejection(token, error);
        }

        // Admission is the linearization point. Only accepted work may replace
        // the latest operation or supersede its receipt.
        #[cfg(feature = "test-introspection")]
        if let Some((older, _)) = operations.latest
            && let Some(record) = operations.records.get_mut(&older)
        {
            record.receipt = IntentReceipt::Superseded {
                token: older,
                by: token,
            };
            record.completion.complete();
        }
        operations.next_serial = next_serial;
        operations.latest = Some((token, serial));
        #[cfg(feature = "test-introspection")]
        operations.records.put(
            token,
            OperationRecord {
                serial,
                receipt: IntentReceipt::Accepted { token },
                completion: Arc::new(CompletionSignal::new()),
            },
        );
        drop(operations);
        drop(mutation_guard);
        IntentReceipt::Accepted { token }
    }

    #[cfg(feature = "test-introspection")]
    pub fn latest_demand(&self) -> Option<Arc<TableViewportDemand<ColumnKey>>> {
        self.inner
            .last_demand
            .lock()
            .as_ref()
            .and_then(TableDemandReceiver::latest)
    }

    #[cfg(feature = "test-introspection")]
    pub fn defer_worker_completion(&self, token: IntentToken) {
        self.inner
            .operations
            .lock()
            .deferred
            .entry(token)
            .or_insert_with(|| Arc::new(CompletionGate::new()));
    }

    #[cfg(feature = "test-introspection")]
    pub async fn complete_worker(&self, token: IntentToken) {
        let gate = self.inner.operations.lock().deferred.remove(&token);
        if let Some(gate) = gate {
            gate.release();
        }
        let completion = self
            .inner
            .operations
            .lock()
            .records
            .peek(&token)
            .map(|record| Arc::clone(&record.completion));
        if let Some(completion) = completion {
            completion.wait().await;
        }
    }

    #[cfg(feature = "test-introspection")]
    pub fn receipt_for(&self, token: IntentToken) -> IntentReceipt {
        self.inner
            .operations
            .lock()
            .records
            .peek(&token)
            .map_or_else(
                || {
                    rejection(
                        token,
                        TableDataError::invalid("unknown in-memory source operation"),
                    )
                },
                |record| record.receipt.clone(),
            )
    }

    #[cfg(feature = "test-introspection")]
    pub async fn wait_for_revision(&self, predicate: impl Fn(DataRevisions) -> bool) {
        while !predicate(self.snapshot().revisions) {
            tokio::task::yield_now().await;
        }
    }

    #[cfg(feature = "test-introspection")]
    pub fn operation_record_count(&self) -> usize {
        self.inner.operations.lock().records.len()
    }

    #[cfg(feature = "test-introspection")]
    pub fn worker_probe(&self) -> InMemoryWorkerProbe {
        InMemoryWorkerProbe {
            in_flight: Arc::clone(&self.inner.worker_count),
            changed: Arc::clone(&self.inner.worker_changed),
        }
    }

    #[cfg(feature = "test-introspection")]
    pub fn resume_worker_dequeue(&self) {
        self.inner.worker_dequeue.resume();
    }
}

fn same_page_request(left: Option<PageRequest>, right: Option<PageRequest>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.index == right.index && left.size == right.size,
        _ => false,
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    InMemoryTableControls<CellInput, RowKey, ColumnKey>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    pub fn request_filter(
        &self,
        token: IntentToken,
        predicate: Option<InMemoryFilter<CellInput>>,
    ) -> IntentReceipt {
        let source = InMemoryTableDataSource {
            inner: Arc::clone(&self.inner),
        };
        source.enqueue_query(token, QueryKind::Filter, move |config| {
            config.filter = predicate;
        })
    }

    pub fn request_page(&self, request: PageRequest) -> IntentReceipt {
        let source = InMemoryTableDataSource {
            inner: Arc::clone(&self.inner),
        };
        source.enqueue_query(request.token, QueryKind::Page, move |config| {
            config.page = Some(request);
        })
    }

    pub fn clear_page(&self, token: IntentToken) -> IntentReceipt {
        let source = InMemoryTableDataSource {
            inner: Arc::clone(&self.inner),
        };
        source.enqueue_query(token, QueryKind::Page, |config| {
            config.page = None;
        })
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> TableDataSource<CellInput, RowKey, ColumnKey>
    for InMemoryTableDataSource<CellInput, RowKey, ColumnKey>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    fn snapshot(&self) -> Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>> {
        self.inner.snapshot.load_full()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableDataBinding<CellInput, RowKey, ColumnKey>, TableDataError> {
        self.inner.changes.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>> =
                self.inner.snapshot.load_full();
            snapshot
        })
    }

    fn open_demand(&self) -> TableDemandLease<ColumnKey> {
        let retention_policy = if cfg!(feature = "test-introspection") {
            TableDemandRetentionPolicy::Unbounded
        } else {
            TableDemandRetentionPolicy::Discard
        };
        let (lease, receiver) = table_demand_channel(retention_policy);
        #[cfg(feature = "test-introspection")]
        {
            *self.inner.last_demand.lock() = Some(receiver);
        }
        #[cfg(not(feature = "test-introspection"))]
        drop(receiver);
        lease
    }

    fn request_sort(&self, request: SortRequest<ColumnKey>) -> IntentReceipt {
        self.enqueue_query(request.token, QueryKind::Sort, move |config| {
            config.sort = request.descriptors;
        })
    }

    fn refresh(&self, token: IntentToken) -> IntentReceipt {
        let mutation_guard = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        let Ok(demand_generation) = checked_next(old.demand_generation, "data demand generation")
        else {
            return rejection(
                token,
                TableDataError::invalid("data demand generation exhausted"),
            );
        };
        let mut sequence = self.inner.sequence.lock();
        let Ok(next_sequence) = checked_next(*sequence, "data change sequence") else {
            return rejection(
                token,
                TableDataError::invalid("data change sequence exhausted"),
            );
        };
        let snapshot = Arc::new(InMemoryDataSnapshot {
            values: Arc::clone(&old.values),
            keys: Arc::clone(&old.keys),
            key_to_storage: Arc::clone(&old.key_to_storage),
            display: Arc::clone(&old.display),
            query_display: Arc::clone(&old.query_display),
            revisions: old.revisions,
            demand_generation,
            committed: old.committed.clone(),
            query: old.query.clone(),
        });
        self.inner.snapshot.store(snapshot);
        *sequence = next_sequence;
        drop(sequence);
        self.inner.changes.publish_after_unlock(
            TableChangeSet::Data(DataChangeSet {
                sequence: next_sequence,
                revisions: old.revisions,
                kind: DataChangeKind::Reset,
            }),
            mutation_guard,
        );
        IntentReceipt::Accepted { token }
    }

    fn retry(&self, request: TableRetryRequest<ColumnKey>) -> IntentReceipt {
        if request.data_generation != self.snapshot().demand_generation {
            return rejection(
                request.token,
                TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "retry targets a stale data generation",
                ),
            );
        }
        IntentReceipt::Accepted {
            token: request.token,
        }
    }
}

struct PreparedReplacement<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>
{
    snapshot: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    revisions: DataRevisions,
    kind: DataChangeKind<ColumnKey>,
}

fn comparators_for<CellInput, ColumnKey: TableKey>(
    query: &QueryConfig<CellInput, ColumnKey>,
    registry: &RwLock<FxHashMap<ColumnKey, InMemoryComparator<CellInput>>>,
) -> Result<FxHashMap<ColumnKey, InMemoryComparator<CellInput>>, TableDataError> {
    let registry = registry.read();
    query
        .sort
        .iter()
        .map(|descriptor| {
            registry
                .get(&descriptor.column)
                .cloned()
                .map(|comparator| (descriptor.column.clone(), comparator))
                .ok_or_else(|| {
                    TableDataError::invalid("sort references a column without a comparator")
                })
        })
        .collect()
}

fn prepare_replacement<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    old: &Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    values: Arc<[CellInput]>,
    keys: Arc<[RowKey]>,
    key_to_storage: Arc<FxHashMap<RowKey, usize>>,
    comparators: &FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
) -> Result<Option<PreparedReplacement<CellInput, RowKey, ColumnKey>>, TableDataError>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    let same_membership =
        old.keys.len() == keys.len() && keys.iter().all(|key| old.key_to_storage.contains_key(key));
    let same_order = same_membership && old.keys.as_ref() == keys.as_ref();
    let values_changed = if same_membership {
        keys.iter().enumerate().any(|(new_index, key)| {
            let old_index = *old
                .key_to_storage
                .get(key)
                .expect("same-membership key must be indexed");
            old.values[old_index] != values[new_index]
        })
    } else {
        true
    };

    let query = old.query.clone();
    let computed = compute_display_for(&values, &query, comparators);
    let old_display_keys: Vec<_> = old
        .display
        .iter()
        .filter_map(|&index| old.keys.get(index))
        .collect();
    let new_display_keys: Vec<_> = computed
        .display
        .iter()
        .filter_map(|&index| keys.get(index))
        .collect();
    let old_query_keys: Vec<_> = old
        .query_display
        .iter()
        .filter_map(|&index| old.keys.get(index))
        .collect();
    let new_query_keys: Vec<_> = computed
        .pre_page
        .iter()
        .filter_map(|&index| keys.get(index))
        .collect();
    let display_order_changed = old_display_keys != new_display_keys;
    let query_order_changed = old_query_keys != new_query_keys;
    let display_membership_changed = {
        let old_set: FxHashSet<_> = old_display_keys.iter().copied().collect();
        let new_set: FxHashSet<_> = new_display_keys.iter().copied().collect();
        old_set != new_set
    };
    let query_membership_changed = {
        let old_set: FxHashSet<_> = old_query_keys.iter().copied().collect();
        let new_set: FxHashSet<_> = new_query_keys.iter().copied().collect();
        old_set != new_set
    };

    let mut revisions = old.revisions;
    if values_changed {
        revisions.content = checked_next(revisions.content, "data content revision")?;
    }
    if !same_order || display_order_changed || query_order_changed {
        revisions.ordering = checked_next(revisions.ordering, "data ordering revision")?;
    }
    if !same_membership || query_membership_changed {
        revisions.universe = checked_next(revisions.universe, "data universe revision")?;
    }
    if revisions == old.revisions {
        return Ok(None);
    }
    let demand_generation = if same_membership && !display_order_changed && !query_order_changed {
        old.demand_generation
    } else {
        checked_next(old.demand_generation, "data demand generation")?
    };
    let mut committed = old.committed.clone();
    committed.page = query
        .page
        .map(|page| committed_page(page, computed.pre_page_count()));
    let kind = if !same_membership || display_membership_changed || query_membership_changed {
        DataChangeKind::Universe
    } else if !same_order || display_order_changed || query_order_changed {
        DataChangeKind::Ordering
    } else {
        DataChangeKind::Rows(smallvec::smallvec![
            AxisRange::new(TableIndex::ZERO, table_index_len(old.display.len())?).map_err(
                |error| TableDataError::invalid(format!("invalid changed range: {error}"))
            )?
        ])
    };
    Ok(Some(PreparedReplacement {
        snapshot: Arc::new(InMemoryDataSnapshot {
            values,
            keys,
            key_to_storage,
            display: computed.display.into(),
            query_display: computed.pre_page.into(),
            revisions,
            demand_generation,
            committed,
            query,
        }),
        revisions,
        kind,
    }))
}

async fn data_worker<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    inner: Weak<DataInner<CellInput, RowKey, ColumnKey>>,
    mut receiver: mpsc::Receiver<DataWork<CellInput, RowKey, ColumnKey>>,
    cancellation: CancellationToken,
    _guard: WorkerCountGuard,
    #[cfg(feature = "test-introspection")] worker_dequeue: Arc<WorkerDequeueGate>,
) where
    CellInput: PartialEq + Send + Sync + 'static,
{
    type Pending<CellInput, RowKey, ColumnKey> =
        BoxFuture<'static, Option<(DataWork<CellInput, RowKey, ColumnKey>, ComputedQuery)>>;
    let mut pending = FuturesUnordered::<Pending<CellInput, RowKey, ColumnKey>>::new();
    loop {
        #[cfg(feature = "test-introspection")]
        {
            if !worker_dequeue.wait(&cancellation).await {
                break;
            }
        }
        tokio::select! {
            biased;
            () = cancellation.cancelled() => break,
            work = receiver.recv() => {
                let Some(work) = work else {
                    if pending.is_empty() {
                        break;
                    }
                    continue;
                };
                let display = compute_display(&work);
                #[cfg(feature = "test-introspection")]
                let cancellation = cancellation.clone();
                pending.push(Box::pin(async move {
                    #[cfg(feature = "test-introspection")]
                    if let Some(gate) = &work.defer
                        && !gate.wait(&cancellation).await
                    {
                        return None;
                    }
                    Some((work, display))
                }));
            }
            completed = pending.next(), if !pending.is_empty() => {
                let Some(Some((work, display))) = completed else {
                    continue;
                };
                let Some(inner) = inner.upgrade() else {
                    break;
                };
                publish_query(&inner, work, display);
            }
        }
    }
}

fn compute_display<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    work: &DataWork<CellInput, RowKey, ColumnKey>,
) -> ComputedQuery
where
    CellInput: Send + Sync + 'static,
{
    let display = compute_display_for(&work.values, &work.config, &work.comparators);
    let pre_page_order_changed =
        work.base_snapshot.query_display.as_ref() != display.pre_page.as_slice();
    let pre_page_membership_changed = if matches!(work.kind, QueryKind::Filter) {
        let old_set: FxHashSet<_> = work.base_snapshot.query_display.iter().copied().collect();
        let new_set: FxHashSet<_> = display.pre_page.iter().copied().collect();
        old_set != new_set
    } else {
        false
    };
    ComputedQuery {
        display,
        pre_page_order_changed,
        pre_page_membership_changed,
    }
}

struct ComputedQuery {
    display: ComputedDisplay,
    pre_page_order_changed: bool,
    pre_page_membership_changed: bool,
}

struct ComputedDisplay {
    display: Vec<usize>,
    pre_page: Vec<usize>,
}

impl ComputedDisplay {
    fn pre_page_count(&self) -> usize {
        self.pre_page.len()
    }
}

fn compute_display_for<CellInput, ColumnKey: TableKey>(
    values: &[CellInput],
    config: &QueryConfig<CellInput, ColumnKey>,
    comparators: &FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
) -> ComputedDisplay
where
    CellInput: Send + Sync + 'static,
{
    let mut display: Vec<usize> = values
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            config
                .filter
                .as_ref()
                .is_none_or(|filter| filter(value))
                .then_some(index)
        })
        .collect();
    if !config.sort.is_empty() {
        display.sort_by(|&left, &right| {
            for descriptor in config.sort.iter() {
                let Some(comparator) = comparators.get(&descriptor.column) else {
                    continue;
                };
                let ordering = comparator(&values[left], &values[right]);
                let ordering = match descriptor.direction {
                    SortDirection::Ascending => ordering,
                    SortDirection::Descending => ordering.reverse(),
                };
                if !ordering.is_eq() {
                    return ordering;
                }
            }
            CmpOrdering::Equal
        });
    }
    let pre_page = display.clone();
    if let Some(page) = config.page {
        let size = page.size.get();
        let start = page.index.saturating_mul(size);
        let start = usize::try_from(start)
            .unwrap_or(usize::MAX)
            .min(display.len());
        let end = usize::try_from(size)
            .ok()
            .and_then(|size| start.checked_add(size))
            .unwrap_or(usize::MAX)
            .min(display.len());
        display = display[start..end].to_vec();
    }
    ComputedDisplay { display, pre_page }
}

fn committed_page(page: PageRequest, pre_page_count: usize) -> CommittedPage {
    CommittedPage {
        index: page.index,
        size: page.size.get(),
        total_pages: Some(
            u64::try_from(pre_page_count)
                .unwrap_or(u64::MAX)
                .div_ceil(page.size.get()),
        ),
    }
}

struct QueryTransition<ColumnKey: TableKey> {
    revisions: DataRevisions,
    demand_generation: u64,
    committed: CommittedDataState<ColumnKey>,
    kind: DataChangeKind<ColumnKey>,
}

fn prepare_query_transition<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    old: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
    work: &DataWork<CellInput, RowKey, ColumnKey>,
    computed: &ComputedQuery,
) -> Result<QueryTransition<ColumnKey>, TableDataError>
where
    CellInput: Send + Sync + 'static,
{
    let mut revisions = old.revisions;
    match work.kind {
        QueryKind::Sort => {
            revisions.ordering = checked_next(revisions.ordering, "data ordering revision")?;
        }
        QueryKind::Filter => {
            if computed.pre_page_order_changed {
                revisions.ordering = checked_next(revisions.ordering, "data ordering revision")?;
            }
            if computed.pre_page_membership_changed {
                revisions.universe = checked_next(revisions.universe, "data universe revision")?;
            }
        }
        QueryKind::Page => {
            revisions.ordering = checked_next(revisions.ordering, "data ordering revision")?;
            revisions.universe = checked_next(revisions.universe, "data universe revision")?;
        }
    }
    let mut committed = old.committed.clone();
    committed.sort = CommittedSort::new(Arc::clone(&work.config.sort))?;
    committed.page = work
        .config
        .page
        .map(|page| committed_page(page, computed.display.pre_page_count()));
    if matches!(work.kind, QueryKind::Filter) {
        committed.filter_revision =
            checked_next(committed.filter_revision, "committed filter revision")?;
    }
    let kind = match work.kind {
        QueryKind::Sort => DataChangeKind::Ordering,
        QueryKind::Filter if computed.pre_page_membership_changed => DataChangeKind::Universe,
        QueryKind::Filter if computed.pre_page_order_changed => DataChangeKind::Ordering,
        QueryKind::Filter => DataChangeKind::Reset,
        QueryKind::Page => DataChangeKind::Universe,
    };
    Ok(QueryTransition {
        revisions,
        demand_generation: checked_next(old.demand_generation, "data demand generation")?,
        committed,
        kind,
    })
}

fn publish_query<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    inner: &Arc<DataInner<CellInput, RowKey, ColumnKey>>,
    work: DataWork<CellInput, RowKey, ColumnKey>,
    computed: ComputedQuery,
) where
    CellInput: PartialEq + Send + Sync + 'static,
{
    let mutation_guard = inner.mutation.lock();
    if inner.operations.lock().latest != Some((work.token, work.serial)) {
        mark_operation_complete(inner, work.token, work.serial);
        return;
    }
    let old = inner.snapshot.load_full();
    if !Arc::ptr_eq(&old, &work.base_snapshot) {
        fail_operation(
            inner,
            work.token,
            work.serial,
            TableDataError::new(
                TableErrorKind::StaleIntent,
                "source changed after this worker operation was captured",
            ),
        );
        return;
    }
    let transition = match prepare_query_transition(&old, &work, &computed) {
        Ok(transition) => transition,
        Err(error) => {
            fail_operation(inner, work.token, work.serial, error);
            return;
        }
    };
    let mut sequence = inner.sequence.lock();
    let next_sequence = match checked_next(*sequence, "data change sequence") {
        Ok(next) => next,
        Err(error) => {
            fail_operation(inner, work.token, work.serial, error);
            return;
        }
    };
    inner.snapshot.store(Arc::new(InMemoryDataSnapshot {
        values: work.values,
        keys: work.keys,
        key_to_storage: work.key_to_storage,
        display: computed.display.display.into(),
        query_display: computed.display.pre_page.into(),
        revisions: transition.revisions,
        demand_generation: transition.demand_generation,
        committed: transition.committed,
        query: work.config,
    }));
    *sequence = next_sequence;
    drop(sequence);
    let change = TableChangeSet::Data(DataChangeSet {
        sequence: next_sequence,
        revisions: transition.revisions,
        kind: transition.kind,
    });
    inner
        .changes
        .publish_after_unlock_with(change, mutation_guard, || {
            // Complete the committed receipt after the change is guaranteed
            // to be queued but before user callbacks can submit newer work.
            // The broadcaster preserves a bookkeeping panic until this
            // committed change is delivered and both locks are released.
            mark_operation_complete(inner, work.token, work.serial);
        });
}

fn mark_operation_complete<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    inner: &DataInner<CellInput, RowKey, ColumnKey>,
    token: IntentToken,
    serial: u64,
) where
    CellInput: Send + Sync + 'static,
{
    let mut operations = inner.operations.lock();
    if operations
        .latest
        .is_some_and(|latest| latest == (token, serial))
    {
        operations.latest = None;
    }
    #[cfg(feature = "test-introspection")]
    if let Some(record) = operations.records.get_mut(&token)
        && record.serial == serial
    {
        record.completion.complete();
    }
}

fn fail_operation<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    inner: &DataInner<CellInput, RowKey, ColumnKey>,
    token: IntentToken,
    serial: u64,
    error: TableDataError,
) where
    CellInput: Send + Sync + 'static,
{
    let mut operations = inner.operations.lock();
    if operations
        .latest
        .is_some_and(|latest| latest == (token, serial))
    {
        operations.latest = None;
    }
    #[cfg(feature = "test-introspection")]
    if let Some(record) = operations.records.get_mut(&token)
        && record.serial == serial
    {
        record.receipt = rejection(token, error);
        record.completion.complete();
    }
    #[cfg(not(feature = "test-introspection"))]
    let _ = error;
}

// Column adapters follow below. They share only the validated vocabulary and
// worker probe; data and column revision domains remain strictly independent.

struct ColumnOverride<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    key: ColumnKey,
    width: f64,
    descriptor: Arc<TableColumnDescriptor<CellInput, ColumnKey>>,
}

#[derive(Clone, Debug)]
struct ColumnLayoutProvider {
    count: TableIndex,
    solved: SolvedColumnLayout,
}

impl AxisExtentProvider for ColumnLayoutProvider {
    fn count(&self) -> TableIndex {
        self.count
    }

    fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
        self.solved.range_extent(range)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn metric_nodes_visited(&self, range: AxisRange) -> usize {
        self.solved
            .range_extent_with_work(range)
            .map_or(0, |(_, work)| work)
    }
}

pub struct InMemoryColumnSnapshot<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    defaults: Arc<[Arc<TableColumnDescriptor<CellInput, ColumnKey>>]>,
    slots: Arc<FxHashMap<ColumnKey, SlotId>>,
    overrides: SlotMap<ColumnOverride<CellInput, ColumnKey>>,
    intrinsic: SlotMap<f64>,
    index: ColumnIndex,
    revisions: ColumnRevisions,
    metrics: kui::composites::AxisExtentSnapshot,
    summary: ColumnLayoutSummary,
    layout_cache: Arc<ArcSwapOption<ColumnLayoutSnapshot>>,
    #[cfg(feature = "test-introspection")]
    layout_resolution_work: AtomicUsize,
}

#[cfg(feature = "test-introspection")]
impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    InMemoryColumnSnapshot<CellInput, ColumnKey>
{
    pub fn reset_layout_resolution_work(&self) {
        self.layout_resolution_work.store(0, Ordering::Release);
    }

    pub fn layout_resolution_work(&self) -> usize {
        self.layout_resolution_work.load(Ordering::Acquire)
    }

    fn record_layout_resolution_work(&self, amount: usize) {
        let _ = self.layout_resolution_work.fetch_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| current.checked_add(amount),
        );
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    TableColumnSnapshot<CellInput, ColumnKey> for InMemoryColumnSnapshot<CellInput, ColumnKey>
{
    fn revisions(&self) -> ColumnRevisions {
        self.revisions
    }

    fn column_count(&self) -> TableIndex {
        self.index.count()
    }

    fn column_key(&self, column: TableIndex) -> TableLoadState<ColumnKey> {
        let Some(slot) = self.index.slot_at(column) else {
            return TableLoadState::Empty;
        };
        let Ok(slot) = usize::try_from(slot.get()) else {
            return TableLoadState::Empty;
        };
        self.defaults
            .get(slot)
            .map(|descriptor| TableLoadState::Ready(descriptor.key().clone()))
            .unwrap_or(TableLoadState::Empty)
    }

    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<CellInput, ColumnKey>>> {
        let Some(slot) = self.index.slot_at(column) else {
            return TableLoadState::Empty;
        };
        if let Some(overridden) = self.overrides.get(slot.get()) {
            return TableLoadState::Ready(Arc::clone(&overridden.descriptor));
        }
        let Ok(slot) = usize::try_from(slot.get()) else {
            return TableLoadState::Empty;
        };
        self.defaults
            .get(slot)
            .cloned()
            .map_or(TableLoadState::Empty, TableLoadState::Ready)
    }

    fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
        self.metrics.clone()
    }

    fn layout_summary(&self) -> ColumnLayoutSummary {
        self.summary.clone()
    }

    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError> {
        if let Some(cached) = self.layout_cache.load_full()
            && cached.constraint_width.to_bits() == constraint_width.to_bits()
            && cached.revisions == self.revisions
        {
            return Ok((*cached).clone());
        }

        let solved = self.index.solve(constraint_width)?;
        #[cfg(feature = "test-introspection")]
        self.record_layout_resolution_work(solved.diagnostics().solve_nodes);
        let total_estimate = solved.total_extent();
        let metrics = AxisExtents::provider_backed(Arc::new(ColumnLayoutProvider {
            count: self.index.count(),
            solved,
        }))
        .map_err(|error| {
            TableDataError::invalid(format!("invalid resolved column metrics: {error}"))
        })?
        .snapshot();
        let layout = ColumnLayoutSnapshot {
            revisions: self.revisions,
            constraint_width,
            metrics,
            total_estimate,
        };
        Ok((*super::column::publish_layout_cache(&self.layout_cache, Arc::new(layout))).clone())
    }

    fn layout_for_resize_preview(
        &self,
        constraint_width: f64,
        column: &ColumnKey,
        observed_index: TableIndex,
        width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        match self.column_key(observed_index) {
            TableLoadState::Ready(observed) if &observed == column => {}
            TableLoadState::Error(error) => return Err(error),
            _ => {
                return Err(TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "resize preview stable key no longer matches its observed index",
                ));
            }
        }
        let Some(slot) = self.index.slot_at(observed_index) else {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize preview column left the captured snapshot",
            ));
        };
        let descriptor = descriptor_for_slot(self, slot);
        if descriptor
            .as_ref()
            .is_none_or(|descriptor| descriptor.key() != column)
        {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize preview stable key no longer matches its observed index",
            ));
        }
        let bounds = descriptor
            .and_then(|descriptor| descriptor.capabilities().resize_bounds)
            .ok_or_else(|| {
                TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "resize preview column is no longer resizable",
                )
            })?;
        let width = bounds.clamp(width)?;
        let preview_index = self
            .index
            .update_policy(slot, ColumnPolicy::Fixed { width })?;
        let solved = preview_index.solve(constraint_width)?;
        #[cfg(feature = "test-introspection")]
        self.record_layout_resolution_work(solved.diagnostics().solve_nodes);
        let total_estimate = solved.total_extent();
        let metrics = AxisExtents::provider_backed(Arc::new(ColumnLayoutProvider {
            count: preview_index.count(),
            solved,
        }))
        .map_err(|error| {
            TableDataError::invalid(format!("invalid resize preview metrics: {error}"))
        })?
        .snapshot();
        Ok(ColumnLayoutSnapshot {
            revisions: self.revisions,
            constraint_width,
            metrics,
            total_estimate,
        })
    }

    fn display_index_of(&self, key: &ColumnKey) -> Option<TableIndex> {
        self.slots
            .get(key)
            .and_then(|slot| self.index.rank_of(*slot))
    }
}

enum ColumnWork<ColumnKey> {
    Measurements(ColumnMeasurementBatch<ColumnKey>),
}

struct ColumnInner<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    snapshot: ArcSwap<InMemoryColumnSnapshot<CellInput, ColumnKey>>,
    mutation: Mutex<()>,
    sequence: Mutex<u64>,
    changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    work_tx: mpsc::Sender<ColumnWork<ColumnKey>>,
    cancellation: CancellationToken,
    #[cfg(feature = "test-introspection")]
    worker_count: Arc<AtomicUsize>,
    #[cfg(feature = "test-introspection")]
    worker_changed: Arc<Notify>,
    #[cfg(feature = "test-introspection")]
    worker_dequeue: Arc<WorkerDequeueGate>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Drop
    for ColumnInner<CellInput, ColumnKey>
{
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub struct InMemoryTableColumnSource<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    inner: Arc<ColumnInner<CellInput, ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for InMemoryTableColumnSource<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

pub struct InMemoryTableColumnControls<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    inner: Arc<ColumnInner<CellInput, ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for InMemoryTableColumnControls<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    InMemoryTableColumnSource<CellInput, ColumnKey>
{
    pub fn new(
        runtime: RuntimeContext,
        descriptors: Vec<TableColumnDescriptor<CellInput, ColumnKey>>,
    ) -> Result<Self, TableDataError> {
        Self::construct(runtime, descriptors, false)
    }

    #[cfg(feature = "test-introspection")]
    pub fn new_with_paused_worker(
        runtime: RuntimeContext,
        descriptors: Vec<TableColumnDescriptor<CellInput, ColumnKey>>,
    ) -> Result<Self, TableDataError> {
        Self::construct(runtime, descriptors, true)
    }

    fn construct(
        runtime: RuntimeContext,
        descriptors: Vec<TableColumnDescriptor<CellInput, ColumnKey>>,
        worker_starts_paused: bool,
    ) -> Result<Self, TableDataError> {
        if !validate_stable_keys(
            descriptors
                .iter()
                .map(|descriptor| descriptor.key().clone()),
        ) {
            return Err(TableDataError::invalid(
                "in-memory column descriptors require unique stable keys",
            ));
        }
        table_index_len(descriptors.len())?;
        let defaults: Arc<[Arc<TableColumnDescriptor<CellInput, ColumnKey>>]> = descriptors
            .into_iter()
            .map(Arc::new)
            .collect::<Vec<_>>()
            .into();
        let snapshot = build_initial_column_snapshot(defaults, ColumnRevisions::default())?;
        let (work_tx, work_rx) = mpsc::channel(8);
        let cancellation = runtime.child_token();
        #[cfg(feature = "test-introspection")]
        let worker_count = Arc::new(AtomicUsize::new(0));
        #[cfg(feature = "test-introspection")]
        let worker_changed = Arc::new(Notify::new());
        #[cfg(feature = "test-introspection")]
        let worker_guard = begin_worker(&worker_count, &worker_changed)?;
        #[cfg(not(feature = "test-introspection"))]
        let worker_guard = begin_worker();
        #[cfg(feature = "test-introspection")]
        let worker_dequeue = Arc::new(WorkerDequeueGate::new(worker_starts_paused));
        #[cfg(not(feature = "test-introspection"))]
        let _ = worker_starts_paused;
        let inner = Arc::new(ColumnInner {
            snapshot: ArcSwap::from(snapshot),
            mutation: Mutex::new(()),
            sequence: Mutex::new(0),
            changes: ChangeBroadcaster::default(),
            work_tx,
            cancellation: cancellation.clone(),
            #[cfg(feature = "test-introspection")]
            worker_count: Arc::clone(&worker_count),
            #[cfg(feature = "test-introspection")]
            worker_changed: Arc::clone(&worker_changed),
            #[cfg(feature = "test-introspection")]
            worker_dequeue: Arc::clone(&worker_dequeue),
        });
        #[cfg(feature = "test-introspection")]
        runtime.spawn(column_worker(
            Arc::downgrade(&inner),
            work_rx,
            cancellation,
            worker_guard,
            worker_dequeue,
        ));
        #[cfg(not(feature = "test-introspection"))]
        runtime.spawn(column_worker(
            Arc::downgrade(&inner),
            work_rx,
            cancellation,
            worker_guard,
        ));
        Ok(Self { inner })
    }

    pub fn snapshot(&self) -> Arc<InMemoryColumnSnapshot<CellInput, ColumnKey>> {
        self.inner.snapshot.load_full()
    }

    pub fn controls(&self) -> InMemoryTableColumnControls<CellInput, ColumnKey> {
        InMemoryTableColumnControls {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn width_overrides(&self) -> Arc<[(ColumnKey, f64)]> {
        let snapshot = self.snapshot();
        let mut overrides =
            Vec::with_capacity(usize::try_from(snapshot.overrides.len()).unwrap_or(usize::MAX));
        snapshot
            .overrides
            .for_each(|_, value| overrides.push((value.key.clone(), value.width)));
        overrides.into()
    }

    #[cfg(feature = "test-introspection")]
    pub fn worker_probe(&self) -> InMemoryWorkerProbe {
        InMemoryWorkerProbe {
            in_flight: Arc::clone(&self.inner.worker_count),
            changed: Arc::clone(&self.inner.worker_changed),
        }
    }

    #[cfg(feature = "test-introspection")]
    pub fn resume_worker_dequeue(&self) {
        self.inner.worker_dequeue.resume();
    }

    #[cfg(feature = "test-introspection")]
    pub fn measurement_mailbox_capacity(&self) -> usize {
        self.inner.work_tx.capacity()
    }

    #[cfg(feature = "test-introspection")]
    pub fn intrinsic_measurement(&self, key: &ColumnKey) -> Option<f64> {
        let snapshot = self.snapshot();
        snapshot
            .slots
            .get(key)
            .and_then(|slot| snapshot.intrinsic.get(slot.get()))
            .as_deref()
            .copied()
    }

    #[cfg(feature = "test-introspection")]
    pub async fn wait_for_revision(&self, predicate: impl Fn(ColumnRevisions) -> bool) {
        while !predicate(self.snapshot().revisions) {
            tokio::task::yield_now().await;
        }
    }

    fn commit_sync(
        &self,
        snapshot: Arc<InMemoryColumnSnapshot<CellInput, ColumnKey>>,
        kind: ColumnChangeKind,
        metric_damage: Option<ColumnMetricDamage<ColumnKey>>,
    ) -> Result<ColumnChangeSet<ColumnKey>, TableDataError> {
        let mut sequence = self.inner.sequence.lock();
        let next_sequence = checked_next(*sequence, "column change sequence")?;
        let revisions = snapshot.revisions;
        self.inner.snapshot.store(snapshot);
        *sequence = next_sequence;
        drop(sequence);
        Ok(ColumnChangeSet {
            sequence: next_sequence,
            revisions,
            kind,
            metric_damage,
        })
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> TableColumnSource<CellInput, ColumnKey>
    for InMemoryTableColumnSource<CellInput, ColumnKey>
{
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>> {
        self.inner.snapshot.load_full()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableColumnBinding<CellInput, ColumnKey>, TableDataError> {
        self.inner.changes.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>> =
                self.inner.snapshot.load_full();
            snapshot
        })
    }

    fn request_resize(&self, request: ResizeRequest<ColumnKey>) -> IntentReceipt {
        let mutation_guard = self.inner.mutation.lock();
        let old = self.snapshot();
        let Some(&slot) = old.slots.get(&request.column) else {
            return rejection(
                request.token,
                TableDataError::invalid("resize references an unknown stable column key"),
            );
        };
        let Some(descriptor) = descriptor_for_slot(&old, slot) else {
            return rejection(
                request.token,
                TableDataError::invalid("resize references an unavailable column descriptor"),
            );
        };
        let Some(bounds) = descriptor.capabilities().resize_bounds else {
            return rejection(
                request.token,
                TableDataError::invalid("column does not support resize intents"),
            );
        };
        let width = match bounds.clamp(request.width) {
            Ok(width) => width,
            Err(error) => return rejection(request.token, error),
        };
        if old
            .overrides
            .get(slot.get())
            .is_some_and(|overridden| overridden.width == width)
        {
            return IntentReceipt::Accepted {
                token: request.token,
            };
        }
        let mut revisions = old.revisions;
        revisions.metrics = match checked_next(revisions.metrics, "column metrics revision") {
            Ok(next) => next,
            Err(error) => return rejection(request.token, error),
        };
        let validated_width = match ColumnWidth::fixed(width) {
            Ok(width) => width,
            Err(error) => return rejection(request.token, error),
        };
        let overrides = match old.overrides.insert(
            slot.get(),
            ColumnOverride {
                key: request.column.clone(),
                width,
                descriptor: Arc::new(descriptor.with_width(validated_width)),
            },
        ) {
            Ok(overrides) => overrides,
            Err(error) => return rejection(request.token, error),
        };
        let index = match old.index.update_policy(slot, ColumnPolicy::Fixed { width }) {
            Ok(index) => index,
            Err(error) => return rejection(request.token, error),
        };
        let snapshot = match column_snapshot_from_parts(
            Arc::clone(&old.defaults),
            Arc::clone(&old.slots),
            overrides,
            old.intrinsic.clone(),
            index,
            revisions,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) => return rejection(request.token, error),
        };
        let Some(display_index) = old.index.rank_of(slot) else {
            return rejection(
                request.token,
                TableDataError::invalid("resize slot is absent from display order"),
            );
        };
        let range = match display_index
            .checked_add(1)
            .and_then(|end| AxisRange::new(display_index, end))
        {
            Ok(range) => range,
            Err(error) => {
                return rejection(
                    request.token,
                    TableDataError::invalid(format!("invalid resize range: {error}")),
                );
            }
        };
        let change = match self.commit_sync(
            snapshot,
            ColumnChangeKind::Metrics(smallvec::smallvec![range]),
            Some(ColumnMetricDamage::Keys(smallvec::smallvec![
                request.column.clone()
            ])),
        ) {
            Ok(change) => change,
            Err(error) => return rejection(request.token, error),
        };
        self.inner
            .changes
            .publish_after_unlock(TableChangeSet::Columns(change), mutation_guard);
        IntentReceipt::Accepted {
            token: request.token,
        }
    }

    fn request_reorder(&self, request: ReorderRequest<ColumnKey>) -> IntentReceipt {
        let mutation_guard = self.inner.mutation.lock();
        let old = self.snapshot();
        let Some(&slot) = old.slots.get(&request.column) else {
            return rejection(
                request.token,
                TableDataError::invalid("reorder references an unknown stable column key"),
            );
        };
        let Some(moved_descriptor) = descriptor_for_slot(&old, slot) else {
            return rejection(
                request.token,
                TableDataError::invalid("reorder references an unavailable column descriptor"),
            );
        };
        if !moved_descriptor.capabilities().reorderable {
            return rejection(
                request.token,
                TableDataError::invalid("column does not support reorder intents"),
            );
        }
        let before = match request.before.as_ref() {
            Some(before) => match old.slots.get(before).copied() {
                Some(before) => Some(before),
                None => {
                    return rejection(
                        request.token,
                        TableDataError::invalid("reorder target is an unknown stable column key"),
                    );
                }
            },
            None => None,
        };
        if request.before.as_ref() == Some(&request.column) {
            return IntentReceipt::Accepted {
                token: request.token,
            };
        }
        let old_rank = old.index.rank_of(slot);
        let index = match old.index.move_before(slot, before) {
            Ok(index) => index,
            Err(error) => return rejection(request.token, error),
        };
        if index.rank_of(slot) == old_rank {
            return IntentReceipt::Accepted {
                token: request.token,
            };
        }
        let mut revisions = old.revisions;
        revisions.order = match checked_next(revisions.order, "column order revision") {
            Ok(next) => next,
            Err(error) => return rejection(request.token, error),
        };
        let snapshot = match column_snapshot_from_parts(
            Arc::clone(&old.defaults),
            Arc::clone(&old.slots),
            old.overrides.clone(),
            old.intrinsic.clone(),
            index,
            revisions,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) => return rejection(request.token, error),
        };
        let change = match self.commit_sync(snapshot, ColumnChangeKind::Order, None) {
            Ok(change) => change,
            Err(error) => return rejection(request.token, error),
        };
        self.inner
            .changes
            .publish_after_unlock(TableChangeSet::Columns(change), mutation_guard);
        IntentReceipt::Accepted {
            token: request.token,
        }
    }

    fn try_submit_measurements(
        &self,
        batch: ColumnMeasurementBatch<ColumnKey>,
    ) -> Result<(), TableDataError> {
        if !batch.origin().matches(self.snapshot().revisions) {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "column measurement origin is stale",
            ));
        }
        if batch
            .measurements()
            .iter()
            .any(|measurement| !measurement.extent.is_finite() || measurement.extent <= 0.0)
        {
            return Err(TableDataError::invalid(
                "column measurements must be finite and positive",
            ));
        }
        self.inner
            .work_tx
            .try_send(ColumnWork::Measurements(batch))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    TableDataError::would_block("column measurement mailbox is saturated")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    TableDataError::invalid("column measurement worker is closed")
                }
            })
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    InMemoryTableColumnControls<CellInput, ColumnKey>
{
    pub fn replace_descriptors(
        &self,
        descriptors: Vec<TableColumnDescriptor<CellInput, ColumnKey>>,
    ) -> Result<(), TableDataError> {
        if !validate_stable_keys(
            descriptors
                .iter()
                .map(|descriptor| descriptor.key().clone()),
        ) {
            return Err(TableDataError::invalid(
                "replacement column descriptors require unique stable keys",
            ));
        }
        table_index_len(descriptors.len())?;
        let mutation_guard = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        let Some(prepared) = prepare_descriptor_replacement(&old, descriptors)? else {
            return Ok(());
        };
        let source = InMemoryTableColumnSource {
            inner: Arc::clone(&self.inner),
        };
        let change =
            source.commit_sync(prepared.snapshot, prepared.kind, prepared.metric_damage)?;
        self.inner
            .changes
            .publish_after_unlock(TableChangeSet::Columns(change), mutation_guard);
        Ok(())
    }

    pub fn replace_width_overrides(
        &self,
        overrides: Arc<[(ColumnKey, f64)]>,
    ) -> Result<(), TableDataError> {
        let mutation_guard = self.inner.mutation.lock();
        let old = self.inner.snapshot.load_full();
        let mut replacement = SlotMap::default();
        let mut replacement_widths = FxHashMap::default();
        for (key, width) in overrides.iter() {
            let validated = ColumnWidth::fixed(*width)?;
            let Some(&slot) = old.slots.get(key) else {
                return Err(TableDataError::invalid(
                    "width override references an unknown stable column key",
                ));
            };
            if replacement_widths.insert(slot, *width).is_some() {
                return Err(TableDataError::invalid(
                    "width override batch contains a duplicate stable column key",
                ));
            }
            let descriptor = old
                .defaults
                .get(usize::try_from(slot.get()).map_err(|_| {
                    TableDataError::invalid("column slot is outside addressable storage")
                })?)
                .ok_or_else(|| TableDataError::invalid("column slot has no descriptor"))?;
            replacement = replacement.insert(
                slot.get(),
                ColumnOverride {
                    key: key.clone(),
                    width: *width,
                    descriptor: Arc::new(descriptor.with_width(validated)),
                },
            )?;
        }
        let mut changed_slots = FxHashSet::default();
        old.overrides.for_each(|slot, value| {
            let slot = SlotId::new(slot);
            if replacement_widths.get(&slot).copied() != Some(value.width) {
                changed_slots.insert(slot);
            }
        });
        for (&slot, &width) in &replacement_widths {
            if old
                .overrides
                .get(slot.get())
                .is_none_or(|value| value.width != width)
            {
                changed_slots.insert(slot);
            }
        }
        if changed_slots.is_empty() {
            return Ok(());
        }
        let mut revisions = old.revisions;
        revisions.metrics = checked_next(revisions.metrics, "column metrics revision")?;
        let mut index = old.index.clone();
        let mut changed_slots: Vec<_> = changed_slots.into_iter().collect();
        changed_slots.sort_unstable_by_key(|slot| slot.get());
        let metric_damage = metric_damage_from_keys(changed_slots.iter().filter_map(|slot| {
            old.defaults
                .get(usize::try_from(slot.get()).ok()?)
                .map(|descriptor| descriptor.key().clone())
        }));
        for slot in changed_slots {
            index = index.update_policy(
                slot,
                effective_column_policy(&old.defaults, &replacement, &old.intrinsic, slot)?,
            )?;
        }
        let snapshot = column_snapshot_from_parts(
            Arc::clone(&old.defaults),
            Arc::clone(&old.slots),
            replacement,
            old.intrinsic.clone(),
            index,
            revisions,
        )?;
        let source = InMemoryTableColumnSource {
            inner: Arc::clone(&self.inner),
        };
        let change = source.commit_sync(snapshot, ColumnChangeKind::Reset, metric_damage)?;
        self.inner
            .changes
            .publish_after_unlock(TableChangeSet::Columns(change), mutation_guard);
        Ok(())
    }
}

struct PreparedDescriptorReplacement<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    snapshot: Arc<InMemoryColumnSnapshot<CellInput, ColumnKey>>,
    kind: ColumnChangeKind,
    metric_damage: Option<ColumnMetricDamage<ColumnKey>>,
}

struct ColumnStateParts<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    slots: Arc<FxHashMap<ColumnKey, SlotId>>,
    overrides: SlotMap<ColumnOverride<CellInput, ColumnKey>>,
    intrinsic: SlotMap<f64>,
    index: ColumnIndex,
}

fn prepare_descriptor_replacement<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    old: &InMemoryColumnSnapshot<CellInput, ColumnKey>,
    descriptors: Vec<TableColumnDescriptor<CellInput, ColumnKey>>,
) -> Result<Option<PreparedDescriptorReplacement<CellInput, ColumnKey>>, TableDataError> {
    let incoming_keys: FxHashSet<_> = descriptors
        .iter()
        .map(|descriptor| descriptor.key().clone())
        .collect();
    let old_keys: FxHashSet<_> = old
        .defaults
        .iter()
        .map(|descriptor| descriptor.key().clone())
        .collect();
    let same_membership = incoming_keys == old_keys;
    let incoming_order: Vec<_> = descriptors
        .iter()
        .map(|descriptor| descriptor.key().clone())
        .collect();
    let mut incoming: FxHashMap<_, _> = descriptors
        .into_iter()
        .map(|descriptor| (descriptor.key().clone(), Arc::new(descriptor)))
        .collect();
    let content_changed = old.defaults.iter().any(|old_descriptor| {
        incoming
            .get(old_descriptor.key())
            .is_some_and(|new_descriptor| !new_descriptor.same_content_as(old_descriptor))
    });
    let metric_damage = metric_damage_from_keys(old.defaults.iter().filter_map(|old_descriptor| {
        incoming
            .get(old_descriptor.key())
            .and_then(|new_descriptor| {
                (new_descriptor.width() != old_descriptor.width())
                    .then(|| old_descriptor.key().clone())
            })
    }));
    let metrics_changed = metric_damage.is_some();
    let defaults: Arc<[_]> = if same_membership {
        old.defaults
            .iter()
            .map(|descriptor| {
                incoming
                    .remove(descriptor.key())
                    .expect("same-membership descriptor join")
            })
            .collect::<Vec<_>>()
            .into()
    } else {
        incoming_order
            .into_iter()
            .map(|key| incoming.remove(&key).expect("input-order descriptor join"))
            .collect::<Vec<_>>()
            .into()
    };
    let mut revisions = old.revisions;
    if content_changed {
        revisions.content = checked_next(revisions.content, "column content revision")?;
    }
    if !same_membership {
        revisions.schema = checked_next(revisions.schema, "column schema revision")?;
        revisions.order = checked_next(revisions.order, "column order revision")?;
    }
    if metrics_changed {
        revisions.metrics = checked_next(revisions.metrics, "column metrics revision")?;
    }
    if revisions == old.revisions {
        return Ok(None);
    }
    let parts = if same_membership {
        same_schema_column_state(old, &defaults, metrics_changed)?
    } else {
        remapped_column_state(old, &defaults)?
    };
    let snapshot = column_snapshot_from_parts(
        defaults,
        parts.slots,
        parts.overrides,
        parts.intrinsic,
        parts.index,
        revisions,
    )?;
    let kind = if !same_membership {
        ColumnChangeKind::Schema
    } else if metrics_changed {
        ColumnChangeKind::Reset
    } else {
        let range = AxisRange::new(TableIndex::ZERO, snapshot.column_count()).map_err(|error| {
            TableDataError::invalid(format!("invalid descriptor range: {error}"))
        })?;
        ColumnChangeKind::Descriptors(smallvec::smallvec![range])
    };
    Ok(Some(PreparedDescriptorReplacement {
        snapshot,
        kind,
        metric_damage,
    }))
}

fn same_schema_column_state<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    old: &InMemoryColumnSnapshot<CellInput, ColumnKey>,
    defaults: &[Arc<TableColumnDescriptor<CellInput, ColumnKey>>],
    metrics_changed: bool,
) -> Result<ColumnStateParts<CellInput, ColumnKey>, TableDataError> {
    let mut retained = Vec::new();
    old.overrides
        .for_each(|slot, value| retained.push((slot, value.width)));
    let mut overrides = SlotMap::default();
    for (slot, width) in retained {
        let descriptor = defaults
            .get(usize::try_from(slot).map_err(|_| {
                TableDataError::invalid("column slot is outside addressable storage")
            })?)
            .ok_or_else(|| TableDataError::invalid("retained override has no descriptor"))?;
        overrides = overrides.insert(
            slot,
            ColumnOverride {
                key: descriptor.key().clone(),
                width,
                descriptor: Arc::new(descriptor.with_width(ColumnWidth::fixed(width)?)),
            },
        )?;
    }
    let index = if metrics_changed {
        let display = display_slots(&old.index)?;
        let catalog = descriptor_policies(defaults, &old.intrinsic);
        let effective = effective_column_policies(defaults, &overrides, &old.intrinsic)?;
        reorder_index_to_slots(
            ColumnIndex::build_with_catalog(effective, catalog)?,
            &display,
        )?
    } else {
        old.index.clone()
    };
    Ok(ColumnStateParts {
        slots: Arc::clone(&old.slots),
        overrides,
        intrinsic: old.intrinsic.clone(),
        index,
    })
}

fn remapped_column_state<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    old: &InMemoryColumnSnapshot<CellInput, ColumnKey>,
    defaults: &[Arc<TableColumnDescriptor<CellInput, ColumnKey>>],
) -> Result<ColumnStateParts<CellInput, ColumnKey>, TableDataError> {
    let slots = build_column_slots(defaults)?;
    let mut retained = Vec::new();
    old.overrides
        .for_each(|_, value| retained.push((value.key.clone(), value.width)));
    let mut overrides = SlotMap::default();
    for (key, width) in retained {
        let Some(&slot) = slots.get(&key) else {
            continue;
        };
        let descriptor = defaults
            .get(usize::try_from(slot.get()).map_err(|_| {
                TableDataError::invalid("column slot is outside addressable storage")
            })?)
            .ok_or_else(|| TableDataError::invalid("retained override has no descriptor"))?;
        overrides = overrides.insert(
            slot.get(),
            ColumnOverride {
                key,
                width,
                descriptor: Arc::new(descriptor.with_width(ColumnWidth::fixed(width)?)),
            },
        )?;
    }
    let mut retained_intrinsic = Vec::new();
    old.intrinsic
        .for_each(|slot, width| retained_intrinsic.push((slot, *width)));
    let mut intrinsic = SlotMap::default();
    for (old_slot, width) in retained_intrinsic {
        let Some(key) = old
            .defaults
            .get(usize::try_from(old_slot).map_err(|_| {
                TableDataError::invalid("column slot is outside addressable storage")
            })?)
            .map(|descriptor| descriptor.key())
        else {
            continue;
        };
        if let Some(&slot) = slots.get(key) {
            intrinsic = intrinsic.insert(slot.get(), width)?;
        }
    }
    let catalog = descriptor_policies(defaults, &intrinsic);
    let effective = effective_column_policies(defaults, &overrides, &intrinsic)?;
    let index = ColumnIndex::build_with_catalog(effective, catalog)?;
    Ok(ColumnStateParts {
        slots,
        overrides,
        intrinsic,
        index,
    })
}

fn build_initial_column_snapshot<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    defaults: Arc<[Arc<TableColumnDescriptor<CellInput, ColumnKey>>]>,
    revisions: ColumnRevisions,
) -> Result<Arc<InMemoryColumnSnapshot<CellInput, ColumnKey>>, TableDataError> {
    let slots = build_column_slots(&defaults)?;
    let intrinsic = SlotMap::default();
    let overrides = SlotMap::default();
    let catalog = descriptor_policies(&defaults, &intrinsic);
    let index = ColumnIndex::build_with_catalog(catalog.clone(), catalog)?;
    column_snapshot_from_parts(defaults, slots, overrides, intrinsic, index, revisions)
}

fn build_column_slots<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    defaults: &[Arc<TableColumnDescriptor<CellInput, ColumnKey>>],
) -> Result<Arc<FxHashMap<ColumnKey, SlotId>>, TableDataError> {
    table_index_len(defaults.len())?;
    let mut slots = FxHashMap::default();
    for (index, descriptor) in defaults.iter().enumerate() {
        let slot = u64::try_from(index)
            .map(SlotId::new)
            .map_err(|_| TableDataError::invalid("column slot exceeds the u64 index domain"))?;
        if slots.insert(descriptor.key().clone(), slot).is_some() {
            return Err(TableDataError::invalid(
                "column descriptors require unique stable keys",
            ));
        }
    }
    Ok(Arc::new(slots))
}

fn descriptor_policy<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    descriptor: &TableColumnDescriptor<CellInput, ColumnKey>,
    intrinsic: Option<f64>,
) -> ColumnPolicy {
    match descriptor.width().kind() {
        ColumnWidthKind::Fixed(width) => ColumnPolicy::Fixed { width },
        ColumnWidthKind::Flex { weight, min } => ColumnPolicy::Flex { weight, min },
        ColumnWidthKind::Intrinsic { min, max } => ColumnPolicy::Fixed {
            width: canonical_column_extent(intrinsic.unwrap_or(min).clamp(min, max)),
        },
    }
}

fn descriptor_policies<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    defaults: &[Arc<TableColumnDescriptor<CellInput, ColumnKey>>],
    intrinsic: &SlotMap<f64>,
) -> Vec<ColumnPolicy> {
    defaults
        .iter()
        .enumerate()
        .map(|(slot, descriptor)| {
            descriptor_policy(
                descriptor,
                intrinsic
                    .get(u64::try_from(slot).expect("validated column slot"))
                    .as_deref()
                    .copied(),
            )
        })
        .collect()
}

fn effective_column_policy<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    defaults: &[Arc<TableColumnDescriptor<CellInput, ColumnKey>>],
    overrides: &SlotMap<ColumnOverride<CellInput, ColumnKey>>,
    intrinsic: &SlotMap<f64>,
    slot: SlotId,
) -> Result<ColumnPolicy, TableDataError> {
    if let Some(overridden) = overrides.get(slot.get()) {
        return Ok(ColumnPolicy::Fixed {
            width: overridden.width,
        });
    }
    let slot_index = usize::try_from(slot.get())
        .map_err(|_| TableDataError::invalid("column slot is outside addressable storage"))?;
    let descriptor = defaults
        .get(slot_index)
        .ok_or_else(|| TableDataError::invalid("column slot has no descriptor"))?;
    Ok(descriptor_policy(
        descriptor,
        intrinsic.get(slot.get()).as_deref().copied(),
    ))
}

fn effective_column_policies<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    defaults: &[Arc<TableColumnDescriptor<CellInput, ColumnKey>>],
    overrides: &SlotMap<ColumnOverride<CellInput, ColumnKey>>,
    intrinsic: &SlotMap<f64>,
) -> Result<Vec<ColumnPolicy>, TableDataError> {
    defaults
        .iter()
        .enumerate()
        .map(|(raw_slot, _)| {
            let slot = u64::try_from(raw_slot)
                .map(SlotId::new)
                .map_err(|_| TableDataError::invalid("column slot exceeds the u64 index domain"))?;
            effective_column_policy(defaults, overrides, intrinsic, slot)
        })
        .collect()
}

fn descriptor_for_slot<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    snapshot: &InMemoryColumnSnapshot<CellInput, ColumnKey>,
    slot: SlotId,
) -> Option<Arc<TableColumnDescriptor<CellInput, ColumnKey>>> {
    if let Some(overridden) = snapshot.overrides.get(slot.get()) {
        return Some(Arc::clone(&overridden.descriptor));
    }
    usize::try_from(slot.get())
        .ok()
        .and_then(|slot| snapshot.defaults.get(slot).cloned())
}

fn display_slots(index: &ColumnIndex) -> Result<Vec<SlotId>, TableDataError> {
    let capacity = usize::try_from(index.count().get()).map_err(|_| {
        TableDataError::invalid("materialized column order exceeds addressable storage")
    })?;
    let mut slots = Vec::with_capacity(capacity);
    for raw_index in 0..index.count().get() {
        slots.push(index.slot_at(TableIndex::new(raw_index)).ok_or_else(|| {
            TableDataError::invalid("column order is missing a materialized slot")
        })?);
    }
    Ok(slots)
}

fn reorder_index_to_slots(
    mut index: ColumnIndex,
    display: &[SlotId],
) -> Result<ColumnIndex, TableDataError> {
    if index.count().get()
        != u64::try_from(display.len())
            .map_err(|_| TableDataError::invalid("display order exceeds the u64 index domain"))?
    {
        return Err(TableDataError::invalid(
            "display order and column index counts differ",
        ));
    }
    for (raw_index, desired) in display.iter().copied().enumerate() {
        let display_index =
            TableIndex::new(u64::try_from(raw_index).map_err(|_| {
                TableDataError::invalid("column order exceeds the u64 index domain")
            })?);
        let current = index.slot_at(display_index).ok_or_else(|| {
            TableDataError::invalid("column order is missing a materialized slot")
        })?;
        if current != desired {
            index = index.move_before(desired, Some(current))?;
        }
    }
    Ok(index)
}

fn column_snapshot_from_parts<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    defaults: Arc<[Arc<TableColumnDescriptor<CellInput, ColumnKey>>]>,
    slots: Arc<FxHashMap<ColumnKey, SlotId>>,
    overrides: SlotMap<ColumnOverride<CellInput, ColumnKey>>,
    intrinsic: SlotMap<f64>,
    index: ColumnIndex,
    revisions: ColumnRevisions,
) -> Result<Arc<InMemoryColumnSnapshot<CellInput, ColumnKey>>, TableDataError> {
    let count = table_index_len(defaults.len())?;
    if index.count() != count || slots.len() != defaults.len() {
        return Err(TableDataError::invalid(
            "column snapshot schema structures disagree on column count",
        ));
    }
    let solved = index.solve(0.0)?;
    let metrics = AxisExtents::provider_backed(Arc::new(ColumnLayoutProvider { count, solved }))
        .map_err(|error| {
            TableDataError::invalid(format!("invalid column metrics provider: {error}"))
        })?
        .snapshot();
    let fixed_and_min_total = index.fixed_and_min_total();
    let flex_weight_total = index.flex_weight_total();
    let block_summaries = if count == TableIndex::ZERO {
        Arc::from([])
    } else {
        Arc::from([ColumnLayoutBlockSummary {
            range: AxisRange::new(TableIndex::ZERO, count).map_err(|error| {
                TableDataError::invalid(format!("invalid column summary range: {error}"))
            })?,
            fixed_and_min_total,
            flex_weight_total,
        }])
    };
    Ok(Arc::new(InMemoryColumnSnapshot {
        defaults,
        slots,
        overrides,
        intrinsic,
        index,
        revisions,
        metrics,
        summary: ColumnLayoutSummary {
            fixed_and_min_total,
            flex_weight_total,
            block_summaries,
        },
        layout_cache: Arc::new(ArcSwapOption::empty()),
        #[cfg(feature = "test-introspection")]
        layout_resolution_work: AtomicUsize::new(0),
    }))
}

async fn column_worker<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    inner: Weak<ColumnInner<CellInput, ColumnKey>>,
    mut receiver: mpsc::Receiver<ColumnWork<ColumnKey>>,
    cancellation: CancellationToken,
    _guard: WorkerCountGuard,
    #[cfg(feature = "test-introspection")] worker_dequeue: Arc<WorkerDequeueGate>,
) {
    loop {
        #[cfg(feature = "test-introspection")]
        if !worker_dequeue.wait(&cancellation).await {
            break;
        }
        let work = tokio::select! {
            biased;
            () = cancellation.cancelled() => break,
            work = receiver.recv() => match work {
                Some(work) => work,
                None => break,
            },
        };
        let Some(inner) = inner.upgrade() else {
            break;
        };
        match work {
            ColumnWork::Measurements(batch) => {
                apply_measurements(&inner, &batch);
            }
        }
    }
}

fn fold_measurements<ColumnKey: TableKey>(
    measurements: &[ColumnMeasurement<ColumnKey>],
) -> FxHashMap<ColumnKey, (TableIndex, f64)> {
    let mut folded = FxHashMap::<ColumnKey, (TableIndex, f64)>::default();
    for measurement in measurements {
        folded
            .entry(measurement.key.clone())
            .and_modify(|entry| {
                if measurement.extent > entry.1 {
                    *entry = (measurement.index, measurement.extent);
                }
            })
            .or_insert((measurement.index, measurement.extent));
    }
    folded
}

fn store_latent_intrinsic<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    inner: &ColumnInner<CellInput, ColumnKey>,
    old: &InMemoryColumnSnapshot<CellInput, ColumnKey>,
    intrinsic: SlotMap<f64>,
) {
    inner.snapshot.store(Arc::new(InMemoryColumnSnapshot {
        defaults: Arc::clone(&old.defaults),
        slots: Arc::clone(&old.slots),
        overrides: old.overrides.clone(),
        intrinsic,
        index: old.index.clone(),
        revisions: old.revisions,
        metrics: old.metrics.clone(),
        summary: old.summary.clone(),
        layout_cache: Arc::clone(&old.layout_cache),
        #[cfg(feature = "test-introspection")]
        layout_resolution_work: AtomicUsize::new(
            old.layout_resolution_work.load(Ordering::Acquire),
        ),
    }));
}

fn apply_measurements<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    inner: &Arc<ColumnInner<CellInput, ColumnKey>>,
    batch: &ColumnMeasurementBatch<ColumnKey>,
) {
    let mutation_guard = inner.mutation.lock();
    let old = inner.snapshot.load_full();
    if !batch.origin().matches(old.revisions) {
        return;
    }
    let mut intrinsic = old.intrinsic.clone();
    let mut index = old.index.clone();
    let mut changed = smallvec::SmallVec::<[AxisRange; 4]>::new();
    let mut changed_keys = smallvec::SmallVec::<[ColumnKey; 4]>::new();
    let mut overflow = false;
    let mut latent_changed = false;
    let mut geometry_changed = false;
    for (key, (measurement_index, measurement_extent)) in fold_measurements(batch.measurements()) {
        let Some(&slot) = old.slots.get(&key) else {
            continue;
        };
        let Some(display_index) = old.index.rank_of(slot) else {
            continue;
        };
        if display_index != measurement_index {
            continue;
        }
        let Ok(slot_index) = usize::try_from(slot.get()) else {
            continue;
        };
        let Some(descriptor) = old.defaults.get(slot_index) else {
            continue;
        };
        let ColumnWidthKind::Intrinsic { min, max } = descriptor.width().kind() else {
            continue;
        };
        let extent = canonical_column_extent(measurement_extent.clamp(min, max));
        let previous = intrinsic
            .get(slot.get())
            .as_deref()
            .copied()
            .unwrap_or_else(|| canonical_column_extent(min));
        if extent > previous {
            let Ok(updated_intrinsic) = intrinsic.insert(slot.get(), extent) else {
                return;
            };
            intrinsic = updated_intrinsic;
            latent_changed = true;
            if old.overrides.get(slot.get()).is_none() {
                let Ok(updated_index) =
                    index.update_policy(slot, ColumnPolicy::Fixed { width: extent })
                else {
                    return;
                };
                index = updated_index;
                geometry_changed = true;
                if changed.len() < MAX_PUBLISHED_COLUMN_DETAILS
                    && let Ok(end) = display_index.checked_add(1)
                    && let Ok(range) = AxisRange::new(display_index, end)
                {
                    changed.push(range);
                    changed_keys.push(key);
                } else {
                    overflow = true;
                }
            }
        }
    }
    if !latent_changed {
        return;
    }
    if !geometry_changed {
        store_latent_intrinsic(inner, &old, intrinsic);
        return;
    }
    let mut revisions = old.revisions;
    let Ok(next_metrics) = checked_next(revisions.metrics, "column metrics revision") else {
        return;
    };
    revisions.metrics = next_metrics;
    let Ok(snapshot) = column_snapshot_from_parts(
        Arc::clone(&old.defaults),
        Arc::clone(&old.slots),
        old.overrides.clone(),
        intrinsic,
        index,
        revisions,
    ) else {
        return;
    };
    let mut sequence = inner.sequence.lock();
    let Ok(next_sequence) = checked_next(*sequence, "column change sequence") else {
        return;
    };
    inner.snapshot.store(snapshot);
    *sequence = next_sequence;
    drop(sequence);
    let kind = if overflow {
        ColumnChangeKind::Reset
    } else {
        ColumnChangeKind::Metrics(changed)
    };
    let metric_damage = if overflow {
        Some(ColumnMetricDamage::All)
    } else {
        Some(ColumnMetricDamage::Keys(changed_keys))
    };
    let change = TableChangeSet::Columns(ColumnChangeSet {
        sequence: next_sequence,
        revisions,
        kind,
        metric_damage,
    });
    inner.changes.publish_after_unlock(change, mutation_guard);
}
