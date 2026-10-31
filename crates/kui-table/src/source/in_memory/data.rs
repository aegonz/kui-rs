//! The in-memory data source: one immutable snapshot per published query,
//! with sorting, filtering and paging computed off the caller's thread.

#[cfg(feature = "test-introspection")]
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Weak};

use arc_swap::ArcSwap;
use kui::RuntimeContext;
use kui::composites::TableIndex;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
#[cfg(feature = "test-introspection")]
use tokio::sync::Notify;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::source::change::ChangeBroadcaster;
use crate::source::{
    CommittedDataState, DataChangeKind, DataChangeSet, DataRevisions, IntentCompletion,
    IntentReceipt, IntentState, IntentToken, SortRequest, TableChangeListener, TableChangeSet,
    TableDataBinding, TableDataError, TableDataSnapshot, TableDataSource, TableDemandLease,
    TableDemandRetentionPolicy, TableErrorKind, TableKey, TableLoadState, TableRetryRequest,
    table_demand_channel,
};
#[cfg(feature = "test-introspection")]
use crate::source::{TableDemandReceiver, TableViewportDemand};

use super::query::{QueryConfig, validate_query};
use super::storage::RowStore;
use super::worker::{
    IntentLedger, PendingIntent, PendingReplace, Replacement, RowBatch, RowEdit, WorkerExit,
    data_worker,
};
#[cfg(feature = "test-introspection")]
use super::worker::{capture_job, commit_job, compute_job};
use super::{
    InMemoryComparator, InMemoryFilter, InMemoryRowKey, PageRequest, begin_worker, checked_next,
    rejection, table_index_len,
};
#[cfg(feature = "test-introspection")]
use super::{InMemoryWorkerProbe, WorkerDequeueGate};

pub struct InMemoryDataSnapshot<
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
> {
    pub(super) rows: RowStore<CellInput, RowKey>,
    pub(super) display: Arc<[usize]>,
    pub(super) query_display: Arc<[usize]>,
    pub(super) revisions: DataRevisions,
    pub(super) demand_generation: u64,
    pub(super) committed: CommittedDataState<ColumnKey>,
    pub(super) query: QueryConfig<CellInput, ColumnKey>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    /// Resolves a resident row by stable key without scanning display order.
    pub fn row_for_key(&self, key: &RowKey) -> Option<&CellInput> {
        self.rows
            .storage_of(key)
            .and_then(|storage| self.rows.get(storage))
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
        self.rows
            .key(storage)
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
        self.rows
            .get(storage)
            .map_or(TableLoadState::Empty, TableLoadState::Ready)
    }

    fn committed_state(&self) -> &CommittedDataState<ColumnKey> {
        &self.committed
    }
}

pub(super) struct DataInner<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>
{
    pub(super) snapshot: ArcSwap<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    pub(super) mutation: Mutex<()>,
    pub(super) comparators: RwLock<FxHashMap<ColumnKey, InMemoryComparator<CellInput>>>,
    pub(super) sequence: Mutex<u64>,
    pub(super) changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    pub(super) intents: Mutex<IntentLedger<CellInput, RowKey, ColumnKey>>,
    wake: watch::Sender<u64>,
    cancellation: CancellationToken,
    pub(super) row_key: Option<InMemoryRowKey<CellInput, RowKey>>,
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
        Self::construct(runtime, initial_rows(rows)?, None, false)
    }

    #[cfg(feature = "test-introspection")]
    pub fn new_with_paused_worker(
        runtime: RuntimeContext,
        rows: Vec<(RowKey, CellInput)>,
    ) -> Result<Self, TableDataError> {
        Self::construct(runtime, initial_rows(rows)?, None, true)
    }

    /// Rows whose keys `row_key` projects. The rows move into the source's
    /// persistent store, so they arrive by value.
    pub fn from_rows(
        runtime: RuntimeContext,
        rows: Vec<CellInput>,
        row_key: InMemoryRowKey<CellInput, RowKey>,
    ) -> Result<Self, TableDataError> {
        let store = initial_rows(rows.into_iter().map(|row| (row_key(&row), row)))?;
        Self::construct(runtime, store, Some(row_key), false)
    }

    fn construct(
        runtime: RuntimeContext,
        rows: RowStore<CellInput, RowKey>,
        row_key: Option<InMemoryRowKey<CellInput, RowKey>>,
        worker_starts_paused: bool,
    ) -> Result<Self, TableDataError> {
        table_index_len(rows.slot_len())?;
        let display: Arc<[usize]> = rows.live_slots().collect::<Vec<_>>().into();
        let snapshot = Arc::new(InMemoryDataSnapshot {
            rows,
            query_display: Arc::clone(&display),
            display,
            revisions: DataRevisions::default(),
            demand_generation: 0,
            committed: CommittedDataState::default(),
            query: QueryConfig::default(),
        });
        let (wake, wake_rx) = watch::channel(0_u64);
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
            intents: Mutex::new(IntentLedger::default()),
            wake,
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
        let exit = WorkerExit {
            inner: Weak::clone(&weak),
        };
        let blocking = runtime.handle().clone();
        #[cfg(feature = "test-introspection")]
        runtime.spawn(data_worker(
            weak,
            exit,
            wake_rx,
            blocking,
            cancellation,
            worker_guard,
            worker_dequeue,
        ));
        #[cfg(not(feature = "test-introspection"))]
        runtime.spawn(data_worker(
            weak,
            exit,
            wake_rx,
            blocking,
            cancellation,
            worker_guard,
        ));
        Ok(Self { inner })
    }

    pub fn snapshot(&self) -> Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>> {
        self.inner.snapshot.load_full()
    }

    /// Replace every row. Returns at once: the worker builds the store and
    /// recomputes the committed query on the blocking pool, then commits. A
    /// repeated key settles the completion `Rejected`. A replace supersedes
    /// the row intents admitted before it.
    pub fn replace(&self, token: IntentToken, rows: Vec<(RowKey, CellInput)>) -> IntentReceipt {
        self.admit_replace(token, Replacement::Keyed(rows))
    }

    /// [`Self::replace`] for a source built with [`Self::from_rows`]: the
    /// worker projects each row's key.
    pub fn replace_rows(&self, token: IntentToken, rows: Vec<CellInput>) -> IntentReceipt {
        if self.inner.row_key.is_none() {
            return rejection(
                token,
                TableDataError::invalid(
                    "replace_rows requires a source constructed with from_rows",
                ),
            );
        }
        self.admit_replace(token, Replacement::Projected(rows))
    }

    /// O(1) under `intents` alone: no `mutation`, so admission never waits
    /// for a commit, and no pass over the rows.
    fn admit_replace(
        &self,
        token: IntentToken,
        rows: Replacement<CellInput, RowKey>,
    ) -> IntentReceipt {
        let (settler, completion) = IntentCompletion::channel();
        let mut ledger = self.inner.intents.lock();
        if ledger.closed {
            drop(ledger);
            return rejection(
                token,
                TableDataError::invalid("in-memory source worker is closed"),
            );
        }
        let superseded = ledger.rows.admit_replace(PendingReplace { settler, rows });
        drop(ledger);
        self.wake_worker();
        for settler in superseded {
            settler.settle(IntentState::Superseded { by: token });
        }
        IntentReceipt::Accepted { token, completion }
    }

    /// Upsert `rows`: a resident key's row takes the new value, a new key is
    /// inserted. Returns at once; the worker applies the batch after every
    /// row intent admitted before it and publishes only the display rows
    /// that changed. A later `replace` supersedes it. The caller's thread
    /// only collects `rows` into the batch.
    pub fn upsert(
        &self,
        token: IntentToken,
        rows: impl IntoIterator<Item = (RowKey, CellInput)>,
    ) -> IntentReceipt {
        self.admit_edits(
            token,
            rows.into_iter()
                .map(|(key, value)| (key, Some(value)))
                .collect(),
        )
    }

    /// Remove the rows under `keys` (a key with no row is ignored), like
    /// [`Self::upsert`].
    pub fn remove(
        &self,
        token: IntentToken,
        keys: impl IntoIterator<Item = RowKey>,
    ) -> IntentReceipt {
        self.admit_edits(token, keys.into_iter().map(|key| (key, None)).collect())
    }

    /// Start a transaction: upserts and removes that commit as one intent
    /// and one publish.
    pub fn transaction(
        &self,
        token: IntentToken,
    ) -> TableTransaction<'_, CellInput, RowKey, ColumnKey> {
        TableTransaction {
            source: self,
            token,
            edits: Vec::new(),
        }
    }

    /// O(1) under `intents` alone, like [`Self::admit_replace`]. An empty
    /// batch changes nothing and commits at admission.
    fn admit_edits(
        &self,
        token: IntentToken,
        edits: Vec<RowEdit<CellInput, RowKey>>,
    ) -> IntentReceipt {
        if edits.is_empty() {
            return IntentReceipt::committed(token);
        }
        let (settler, completion) = IntentCompletion::channel();
        let mut ledger = self.inner.intents.lock();
        if ledger.closed {
            drop(ledger);
            return rejection(
                token,
                TableDataError::invalid("in-memory source worker is closed"),
            );
        }
        ledger.rows.admit_batch(RowBatch { settler, edits });
        drop(ledger);
        self.wake_worker();
        IntentReceipt::Accepted { token, completion }
    }

    /// Any send wakes the worker; it reads the ledger, not the value.
    fn wake_worker(&self) {
        self.inner.wake.send_modify(|_| {});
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

    /// Admit one query intent: compose it into the desired query, supersede
    /// the pending intent and wake the worker. An intent that leaves the
    /// desired query equal to the committed one commits here and publishes
    /// nothing.
    fn admit_query(
        &self,
        token: IntentToken,
        update: impl FnOnce(&mut QueryConfig<CellInput, ColumnKey>),
    ) -> IntentReceipt {
        let mutation_guard = self.inner.mutation.lock();
        let committed = self.inner.snapshot.load_full();
        let mut ledger = self.inner.intents.lock();
        if ledger
            .pending
            .as_ref()
            .is_some_and(|pending| pending.token == token)
        {
            return rejection(
                token,
                TableDataError::invalid("intent token is already pending"),
            );
        }
        let mut desired = ledger.desired.clone();
        update(&mut desired);
        if let Err(error) = validate_query(&desired, &self.inner.comparators) {
            return rejection(token, error);
        }
        let already_committed = !committed.query.delta(&desired).any();
        if !already_committed {
            if ledger.closed {
                return rejection(
                    token,
                    TableDataError::invalid("in-memory source worker is closed"),
                );
            }
            if checked_next(committed.demand_generation, "data demand generation").is_err() {
                return rejection(
                    token,
                    TableDataError::invalid("data demand generation exhausted"),
                );
            }
        }
        let serial = ledger.next_serial;
        let Some(next_serial) = serial.checked_add(1) else {
            return rejection(
                token,
                TableDataError::invalid("source operation sequence exhausted"),
            );
        };
        ledger.next_serial = next_serial;
        ledger.desired = desired;
        ledger.desired_serial = serial;
        let superseded = ledger.pending.take();
        let receipt = if already_committed {
            ledger.committed_serial = serial;
            IntentReceipt::committed(token)
        } else {
            let (settler, completion) = IntentCompletion::channel();
            ledger.pending = Some(PendingIntent {
                token,
                serial,
                settler,
            });
            IntentReceipt::Accepted { token, completion }
        };
        drop(ledger);
        drop(mutation_guard);
        if let Some(superseded) = superseded {
            superseded
                .settler
                .settle(IntentState::Superseded { by: token });
        }
        if !already_committed {
            self.inner.wake.send_replace(serial);
        }
        receipt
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
    pub async fn wait_for_revision(&self, predicate: impl Fn(DataRevisions) -> bool) {
        while !predicate(self.snapshot().revisions) {
            tokio::task::yield_now().await;
        }
    }

    /// The admitted intents that wait for the worker: the pending query
    /// intent (until it commits) and the row intents not yet captured.
    #[cfg(feature = "test-introspection")]
    pub fn pending_intent_count(&self) -> usize {
        let ledger = self.inner.intents.lock();
        usize::from(ledger.pending.is_some()) + ledger.rows.len()
    }

    /// Run the worker's drain on the calling thread until nothing waits:
    /// the same `capture_job`, `compute_job` and `commit_job` the worker
    /// runs, so listeners run here too. The worker must be paused
    /// (`new_with_paused_worker`, before `resume_worker_dequeue`), so it
    /// never runs a job beside these; drain from one thread at a time. A
    /// panicking callback panics the caller. Benches use it because the
    /// counting allocator counts per thread.
    #[cfg(feature = "test-introspection")]
    pub fn drain_worker_inline(&self) {
        assert!(
            self.inner.worker_dequeue.is_paused(),
            "drain_worker_inline needs a paused worker"
        );
        while let Some(job) = capture_job(&self.inner) {
            // The calling thread stands in for the worker, so the snapshot
            // a commit superseded drops here at once, like the job's work.
            drop(commit_job(&self.inner, compute_job(job)));
        }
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
        source.admit_query(token, move |config| {
            config.filter = predicate;
        })
    }

    pub fn request_page(&self, request: PageRequest) -> IntentReceipt {
        let source = InMemoryTableDataSource {
            inner: Arc::clone(&self.inner),
        };
        source.admit_query(request.token, move |config| {
            config.page = Some(request);
        })
    }

    pub fn clear_page(&self, token: IntentToken) -> IntentReceipt {
        let source = InMemoryTableDataSource {
            inner: Arc::clone(&self.inner),
        };
        source.admit_query(token, |config| {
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
        self.admit_query(request.token, move |config| {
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
            rows: old.rows.clone(),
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
        IntentReceipt::committed(token)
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
        IntentReceipt::committed(request.token)
    }
}

/// Upserts and removes that commit together: one admission, one publish.
/// Built by [`InMemoryTableDataSource::transaction`].
///
/// A key's last edit wins. Across keys the upserts apply before the
/// removes, so a key the transaction inserts never takes the storage place
/// of a row it removes (with no sort, display order is storage order).
#[must_use = "a transaction changes nothing until it commits"]
pub struct TableTransaction<
    'source,
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
> {
    source: &'source InMemoryTableDataSource<CellInput, RowKey, ColumnKey>,
    token: IntentToken,
    edits: Vec<RowEdit<CellInput, RowKey>>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    TableTransaction<'_, CellInput, RowKey, ColumnKey>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    /// Upsert one row when the transaction commits.
    pub fn upsert(&mut self, key: RowKey, value: CellInput) -> &mut Self {
        self.edits.push((key, Some(value)));
        self
    }

    /// Remove one row when the transaction commits.
    pub fn remove(&mut self, key: RowKey) -> &mut Self {
        self.edits.push((key, None));
        self
    }

    /// Admit every edit as one intent: one receipt, one publish.
    pub fn commit(self) -> IntentReceipt {
        self.source.admit_edits(self.token, self.edits)
    }
}

/// A constructor's row store: a replace's key rule, under the constructors'
/// own message.
fn initial_rows<CellInput, RowKey: TableKey>(
    rows: impl IntoIterator<Item = (RowKey, CellInput)>,
) -> Result<RowStore<CellInput, RowKey>, TableDataError> {
    RowStore::from_rows(rows).map_err(|_| {
        TableDataError::invalid("in-memory rows require one unique stable key per value")
    })
}
