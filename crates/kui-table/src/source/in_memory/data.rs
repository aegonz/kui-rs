//! The in-memory data source: one immutable snapshot per published query,
//! with sorting, filtering and paging computed off the caller's thread.

use std::cmp::Ordering as CmpOrdering;
#[cfg(feature = "test-introspection")]
use std::num::NonZeroUsize;
#[cfg(feature = "test-introspection")]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use arc_swap::ArcSwap;
use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use kui::RuntimeContext;
use kui::composites::{AxisRange, TableIndex};
#[cfg(feature = "test-introspection")]
use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
#[cfg(feature = "test-introspection")]
use tokio::sync::Notify;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::source::change::ChangeBroadcaster;
use crate::source::{
    CommittedDataState, CommittedPage, CommittedSort, DataChangeKind, DataChangeSet, DataRevisions,
    IntentReceipt, IntentToken, SortDescriptor, SortDirection, SortRequest, TableChangeListener,
    TableChangeSet, TableDataBinding, TableDataError, TableDataSnapshot, TableDataSource,
    TableDemandLease, TableDemandRetentionPolicy, TableErrorKind, TableKey, TableLoadState,
    TableRetryRequest, table_demand_channel,
};
#[cfg(feature = "test-introspection")]
use crate::source::{TableDemandReceiver, TableViewportDemand};

use super::{
    InMemoryComparator, InMemoryFilter, InMemoryRowKey, PageRequest, WorkerCountGuard,
    begin_worker, checked_next, index_unique_row_keys, rejection, table_index_len,
};
#[cfg(feature = "test-introspection")]
use super::{InMemoryWorkerProbe, WorkerDequeueGate};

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
