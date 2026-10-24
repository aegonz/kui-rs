//! The in-memory data source's latest-wins query worker.
//!
//! Admission (`data.rs`) composes each intent into the desired query, keeps
//! at most one pending intent and wakes the worker through a `watch<u64>`.
//! The worker computes the newest desired query on the blocking pool, one job
//! at a time, and commits it only if no newer intent arrived and the rows it
//! read are still current. Otherwise it computes again: a job is never
//! rejected as stale.

use std::sync::{Arc, Weak};

use rustc_hash::FxHashMap;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::source::{
    DataChangeSet, IntentSettler, IntentState, IntentToken, TableChangeSet, TableDataError,
    TableKey,
};

#[cfg(feature = "test-introspection")]
use super::WorkerDequeueGate;
use super::data::{DataInner, InMemoryDataSnapshot};
use super::query::{
    PreparedQuery, QueryConfig, comparators_for, compute_display_for, prepare_query,
    prepare_query_commit,
};
use super::{InMemoryComparator, WorkerCountGuard, checked_next};

/// The one intent a source may have pending.
pub(super) struct PendingIntent {
    pub(super) token: IntentToken,
    pub(super) serial: u64,
    pub(super) settler: IntentSettler,
}

/// A source's intent bookkeeping. Serials order admissions. `desired` is the
/// query every admitted intent composed into; the published snapshot holds
/// the query admitted at `committed_serial`. `closed` is set once the worker
/// has stopped: from then on no intent can wait for it.
pub(super) struct IntentLedger<CellInput, ColumnKey> {
    pub(super) next_serial: u64,
    pub(super) desired: QueryConfig<CellInput, ColumnKey>,
    pub(super) desired_serial: u64,
    pub(super) committed_serial: u64,
    pub(super) pending: Option<PendingIntent>,
    pub(super) closed: bool,
}

impl<CellInput, ColumnKey> Default for IntentLedger<CellInput, ColumnKey> {
    fn default() -> Self {
        Self {
            next_serial: 1,
            desired: QueryConfig::default(),
            desired_serial: 0,
            committed_serial: 0,
            pending: None,
            closed: false,
        }
    }
}

impl<CellInput, ColumnKey> IntentLedger<CellInput, ColumnKey> {
    /// The published snapshot now holds the query admitted at `serial`.
    /// Returns the pending intent this commit settles.
    pub(super) fn take_settled(&mut self, serial: u64) -> Option<IntentSettler> {
        self.committed_serial = self.committed_serial.max(serial);
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.serial <= serial)
        {
            return self.pending.take().map(|pending| pending.settler);
        }
        None
    }

    /// Give up on the desired query: it becomes `committed` again, and the
    /// pending intent is returned to be rejected.
    fn roll_back(&mut self, committed: QueryConfig<CellInput, ColumnKey>) -> Option<IntentSettler> {
        self.desired = committed;
        self.desired_serial = self.committed_serial;
        self.pending.take().map(|pending| pending.settler)
    }

    const fn is_settled(&self) -> bool {
        self.committed_serial >= self.desired_serial
    }
}

/// Closes the ledger when the worker stops. The worker task owns it, so it
/// drops however the task ends: cancellation, runtime shutdown, or a runtime
/// that drops the task before polling it. Admission reads `closed` under the
/// same locks, so an intent is either rejected at admission or rolled back
/// and rejected here; none waits for a worker that is gone.
pub(super) struct WorkerExit<
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
> {
    pub(super) inner: Weak<DataInner<CellInput, RowKey, ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> Drop
    for WorkerExit<CellInput, RowKey, ColumnKey>
{
    fn drop(&mut self) {
        // A source that is gone took its ledger with it, and dropping the
        // pending settler settled that intent `Rejected`.
        let Some(source) = self.inner.upgrade() else {
            return;
        };
        let mutation_guard = source.mutation.lock();
        let committed = source.snapshot.load_full();
        let mut ledger = source.intents.lock();
        ledger.closed = true;
        let settler = ledger.roll_back(committed.query.clone());
        drop(ledger);
        drop(mutation_guard);
        reject(
            settler,
            TableDataError::invalid("in-memory source worker is closed"),
        );
    }
}

struct QueryJob<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    serial: u64,
    config: QueryConfig<CellInput, ColumnKey>,
    base: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    comparators: FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
}

struct ComputedJob<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    serial: u64,
    config: QueryConfig<CellInput, ColumnKey>,
    base: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    prepared: PreparedQuery,
}

pub(super) async fn data_worker<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    inner: Weak<DataInner<CellInput, RowKey, ColumnKey>>,
    _exit: WorkerExit<CellInput, RowKey, ColumnKey>,
    mut wake: watch::Receiver<u64>,
    blocking: Handle,
    cancellation: CancellationToken,
    _guard: WorkerCountGuard,
    #[cfg(feature = "test-introspection")] worker_dequeue: Arc<WorkerDequeueGate>,
) where
    CellInput: PartialEq + Send + Sync + 'static,
{
    loop {
        tokio::select! {
            biased;
            () = cancellation.cancelled() => return,
            changed = wake.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
        // Drain: compute the newest desired query until the committed one
        // catches up. A wake that lands during the drain is consumed by it.
        loop {
            #[cfg(feature = "test-introspection")]
            if !worker_dequeue.wait(&cancellation).await {
                return;
            }
            wake.mark_unchanged();
            let Some(source) = inner.upgrade() else {
                return;
            };
            let Some(job) = capture_job(&source) else {
                break;
            };
            drop(source);
            let serial = job.serial;
            let computing = blocking.spawn_blocking(move || compute_job(job));
            let joined = tokio::select! {
                biased;
                () = cancellation.cancelled() => return,
                joined = computing => joined,
            };
            let Some(source) = inner.upgrade() else {
                return;
            };
            match joined {
                Ok(computed) => commit_job(&source, computed),
                Err(error) if error.is_panic() => abandon_desired(
                    &source,
                    serial,
                    TableDataError::invalid("a sort comparator or filter predicate panicked"),
                ),
                // The runtime is shutting down.
                Err(_) => return,
            }
        }
    }
}

fn capture_job<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &DataInner<CellInput, RowKey, ColumnKey>,
) -> Option<QueryJob<CellInput, RowKey, ColumnKey>>
where
    CellInput: Send + Sync + 'static,
{
    let (serial, config) = {
        let ledger = source.intents.lock();
        if ledger.is_settled() {
            return None;
        }
        (ledger.desired_serial, ledger.desired.clone())
    };
    match comparators_for(&config, &source.comparators) {
        Ok(comparators) => Some(QueryJob {
            serial,
            config,
            base: source.snapshot.load_full(),
            comparators,
        }),
        Err(error) => {
            abandon_desired(source, serial, error);
            None
        }
    }
}

fn compute_job<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    job: QueryJob<CellInput, RowKey, ColumnKey>,
) -> ComputedJob<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    let computed = compute_display_for(&job.base.values, &job.config, &job.comparators);
    // Every O(rows) step of a query commit happens here, on the blocking
    // pool: `commit_job` holds `mutation`, which the UI thread takes on
    // every admission, and does only pointer checks and arithmetic under it.
    let prepared = prepare_query(&job.base, &job.config, computed);
    ComputedJob {
        serial: job.serial,
        config: job.config,
        base: job.base,
        prepared,
    }
}

fn same_rows<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>(
    left: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
    right: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
) -> bool {
    Arc::ptr_eq(&left.values, &right.values) && Arc::ptr_eq(&left.keys, &right.keys)
}

fn commit_job<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &DataInner<CellInput, RowKey, ColumnKey>,
    job: ComputedJob<CellInput, RowKey, ColumnKey>,
) where
    CellInput: PartialEq + Send + Sync + 'static,
{
    // Under `mutation`: pointer checks, revision arithmetic, one store, the
    // sequence bump and the settle. No pass over rows (`compute_job` did it).
    let mutation_guard = source.mutation.lock();
    let current = source.snapshot.load_full();
    let mut ledger = source.intents.lock();
    // Already committed (by `replace` or at admission), a newer intent
    // arrived, newer rows, or another query array than the one the shift was
    // measured against: the drain loop captures again. The last check cannot
    // fail while the first three pass (only a query commit or `replace`
    // stores a new `query_display`, and either one fails a check above); it
    // makes the off-lock shift valid by construction.
    if ledger.committed_serial >= job.serial
        || ledger.desired_serial != job.serial
        || !same_rows(&current, &job.base)
        || !Arc::ptr_eq(&current.query_display, &job.base.query_display)
    {
        return;
    }
    let commit = match prepare_query_commit(&current, &job.config, job.prepared) {
        Ok(commit) => commit,
        Err(error) => {
            let settler = ledger.roll_back(current.query.clone());
            drop(ledger);
            drop(mutation_guard);
            reject(settler, error);
            return;
        }
    };
    let mut sequence = source.sequence.lock();
    let next_sequence = match checked_next(*sequence, "data change sequence") {
        Ok(next) => next,
        Err(error) => {
            drop(sequence);
            let settler = ledger.roll_back(current.query.clone());
            drop(ledger);
            drop(mutation_guard);
            reject(settler, error);
            return;
        }
    };
    source.snapshot.store(Arc::new(InMemoryDataSnapshot {
        values: Arc::clone(&current.values),
        keys: Arc::clone(&current.keys),
        key_to_storage: Arc::clone(&current.key_to_storage),
        display: commit.display,
        query_display: commit.query_display,
        revisions: commit.revisions,
        demand_generation: commit.demand_generation,
        committed: commit.committed,
        query: job.config,
    }));
    *sequence = next_sequence;
    drop(sequence);
    let settler = ledger.take_settled(job.serial);
    drop(ledger);
    let change = TableChangeSet::Data(DataChangeSet {
        sequence: next_sequence,
        revisions: commit.revisions,
        kind: commit.kind,
    });
    // Settle after the change is queued and the snapshot stored, before
    // listeners run (they may admit newer intents).
    source
        .changes
        .publish_after_unlock_with(change, mutation_guard, move || {
            if let Some(settler) = settler {
                settler.settle(IntentState::Committed);
            }
        });
}

/// Reject the desired query admitted at `serial` (a callback panicked, or a
/// comparator vanished): the desired query rolls back to the committed one.
/// A newer intent is left alone; it computes on the next pass.
fn abandon_desired<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &DataInner<CellInput, RowKey, ColumnKey>,
    serial: u64,
    error: TableDataError,
) where
    CellInput: Send + Sync + 'static,
{
    let mutation_guard = source.mutation.lock();
    let committed = source.snapshot.load_full();
    let mut ledger = source.intents.lock();
    let settler = if ledger.desired_serial == serial && ledger.committed_serial < serial {
        ledger.roll_back(committed.query.clone())
    } else {
        None
    };
    drop(ledger);
    drop(mutation_guard);
    reject(settler, error);
}

fn reject(settler: Option<IntentSettler>, error: TableDataError) {
    if let Some(settler) = settler {
        settler.settle(IntentState::Rejected { error });
    }
}
