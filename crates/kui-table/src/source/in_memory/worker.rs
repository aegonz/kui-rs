//! The in-memory data source's latest-wins worker.
//!
//! Admission (`data.rs`) composes each query intent into the desired query
//! and keeps at most one pending query intent; row intents wait in
//! [`PendingRows`]. Admission wakes the worker through a `watch<u64>`. The
//! worker is the only writer of rows and of the query, and runs one job at a
//! time on the blocking pool: the newest desired query first, else every
//! pending row intent at once under the committed query (a replace rebuilds
//! the display; edits alone patch it). A query job commits only if no newer
//! intent arrived; otherwise it computes again, and is never rejected as
//! stale. A rows job always commits: nothing else writes what it read. While
//! the worker runs, the snapshot a commit supersedes stays with it until no
//! table holds it, and drops on the blocking pool at the worker's next pass
//! over its queue (a wake, or the end of a job).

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
    PreparedQuery, PreparedRows, QueryConfig, RowChanges, comparators_for, compute_display_for,
    patch_display, prepare_query, prepare_query_commit, prepare_replacement,
};
use super::storage::{RowStore, Upserted};
use super::{InMemoryComparator, InMemoryRowKey, WorkerCountGuard, checked_next};

/// The one query intent a source may have pending.
pub(super) struct PendingIntent {
    pub(super) token: IntentToken,
    pub(super) serial: u64,
    pub(super) settler: IntentSettler,
}

/// A replace's rows: keyed by the caller, or keyed on the worker by the
/// source's `row_key` projection (`replace_rows`).
pub(super) enum Replacement<CellInput, RowKey> {
    Keyed(Vec<(RowKey, CellInput)>),
    Projected(Vec<CellInput>),
}

pub(super) struct PendingReplace<CellInput, RowKey> {
    pub(super) settler: IntentSettler,
    pub(super) rows: Replacement<CellInput, RowKey>,
}

/// One row edit: `Some` upserts the value under the key, `None` removes the
/// key's row.
pub(super) type RowEdit<CellInput, RowKey> = (RowKey, Option<CellInput>);

/// One `upsert`, `remove` or transaction: its edits in call order.
pub(super) struct RowBatch<CellInput, RowKey> {
    pub(super) settler: IntentSettler,
    pub(super) edits: Vec<RowEdit<CellInput, RowKey>>,
}

/// Row intents admitted and not yet captured. Admission only moves the
/// caller's `Vec` in; the worker validates and applies it: the replace
/// first, then every batch in admission order. `retired` and
/// `retired_edits` hold the payloads of superseded intents: dropping rows is
/// O(rows), so the next rows job drops them on the blocking pool. Payloads
/// still waiting when the worker stops drop where its task ends, and a
/// source torn down before its next rows job drops them, with its store, on
/// the thread that drops it.
pub(super) struct PendingRows<CellInput, RowKey> {
    pub(super) replace: Option<PendingReplace<CellInput, RowKey>>,
    pub(super) batches: Vec<RowBatch<CellInput, RowKey>>,
    pub(super) retired: Vec<Replacement<CellInput, RowKey>>,
    pub(super) retired_edits: Vec<Vec<RowEdit<CellInput, RowKey>>>,
}

impl<CellInput, RowKey> Default for PendingRows<CellInput, RowKey> {
    fn default() -> Self {
        Self {
            replace: None,
            batches: Vec::new(),
            retired: Vec::new(),
            retired_edits: Vec::new(),
        }
    }
}

impl<CellInput, RowKey> PendingRows<CellInput, RowKey> {
    /// No row intent waits (retired payloads wait for the next rows job).
    pub(super) const fn is_empty(&self) -> bool {
        self.replace.is_none() && self.batches.is_empty()
    }

    /// The row intents waiting for capture.
    #[cfg(feature = "test-introspection")]
    pub(super) fn len(&self) -> usize {
        usize::from(self.replace.is_some()) + self.batches.len()
    }

    /// Admit `replace`. Every row intent admitted before it is superseded:
    /// its settlers come back to be settled `Superseded` after unlocking,
    /// and its payload retires to the worker. O(intents), never O(rows).
    pub(super) fn admit_replace(
        &mut self,
        replace: PendingReplace<CellInput, RowKey>,
    ) -> Vec<IntentSettler> {
        let mut superseded = Vec::new();
        if let Some(earlier) = self.replace.replace(replace) {
            superseded.push(earlier.settler);
            self.retired.push(earlier.rows);
        }
        for batch in self.batches.drain(..) {
            superseded.push(batch.settler);
            self.retired_edits.push(batch.edits);
        }
        superseded
    }

    /// Admit one batch of edits. It applies after every row intent admitted
    /// before it, and every batch commits: none supersedes another. O(1)
    /// amortized.
    pub(super) fn admit_batch(&mut self, batch: RowBatch<CellInput, RowKey>) {
        self.batches.push(batch);
    }

    /// Settle every waiting row intent `Rejected`.
    fn reject(self, error: &TableDataError) {
        if let Some(replace) = self.replace {
            replace.settler.settle(IntentState::Rejected {
                error: error.clone(),
            });
        }
        for batch in self.batches {
            batch.settler.settle(IntentState::Rejected {
                error: error.clone(),
            });
        }
    }
}

/// A source's intent bookkeeping. Serials order query admissions. `desired`
/// is the query every admitted query intent composed into; the published
/// snapshot holds the query admitted at `committed_serial`. `rows` holds the
/// row intents not yet captured. `closed` is set once the worker has
/// stopped: from then on no intent can wait for it.
pub(super) struct IntentLedger<CellInput, RowKey, ColumnKey> {
    pub(super) next_serial: u64,
    pub(super) desired: QueryConfig<CellInput, ColumnKey>,
    pub(super) desired_serial: u64,
    pub(super) committed_serial: u64,
    pub(super) pending: Option<PendingIntent>,
    pub(super) rows: PendingRows<CellInput, RowKey>,
    pub(super) closed: bool,
}

impl<CellInput, RowKey, ColumnKey> Default for IntentLedger<CellInput, RowKey, ColumnKey> {
    fn default() -> Self {
        Self {
            next_serial: 1,
            desired: QueryConfig::default(),
            desired_serial: 0,
            committed_serial: 0,
            pending: None,
            rows: PendingRows::default(),
            closed: false,
        }
    }
}

impl<CellInput, RowKey, ColumnKey> IntentLedger<CellInput, RowKey, ColumnKey> {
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
/// `intents` lock, so an intent is either rejected at admission or rejected
/// here; none waits for a worker that is gone.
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
        // A source that is gone took its ledger with it, and dropping each
        // pending settler settled that intent `Rejected`.
        let Some(source) = self.inner.upgrade() else {
            return;
        };
        let mutation_guard = source.mutation.lock();
        let committed = source.snapshot.load_full();
        let mut ledger = source.intents.lock();
        ledger.closed = true;
        let settler = ledger.roll_back(committed.query.clone());
        let rows = std::mem::take(&mut ledger.rows);
        drop(ledger);
        drop(mutation_guard);
        let error = TableDataError::invalid("in-memory source worker is closed");
        rows.reject(&error);
        reject(settler, error);
    }
}

/// The worker's next unit of work.
pub(super) enum Job<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    Query(QueryJob<CellInput, RowKey, ColumnKey>),
    Rows(RowsJob<CellInput, RowKey, ColumnKey>),
}

impl<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>
    Job<CellInput, RowKey, ColumnKey>
{
    /// The desired-query serial a query job computes; a rows job has none.
    const fn query_serial(&self) -> Option<u64> {
        match self {
            Self::Query(job) => Some(job.serial),
            Self::Rows(_) => None,
        }
    }
}

/// A job's result, ready to commit.
#[expect(
    clippy::large_enum_variant,
    reason = "one value per job, moved once out of spawn_blocking; a Box would allocate per row intent"
)]
pub(super) enum Computed<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    Query(ComputedJob<CellInput, RowKey, ColumnKey>),
    Rows(ComputedRows<CellInput, RowKey, ColumnKey>),
}

pub(super) struct QueryJob<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>
{
    serial: u64,
    config: QueryConfig<CellInput, ColumnKey>,
    base: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    comparators: FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
}

pub(super) struct ComputedJob<
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
> {
    serial: u64,
    config: QueryConfig<CellInput, ColumnKey>,
    base: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    prepared: PreparedQuery,
}

/// Every row intent pending at capture, applied over `base` under its
/// committed query.
pub(super) struct RowsJob<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    base: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    rows: PendingRows<CellInput, RowKey>,
    comparators: FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
    row_key: Option<InMemoryRowKey<CellInput, RowKey>>,
}

pub(super) struct ComputedRows<
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
> {
    base: Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>,
    /// `None`: the intents change nothing, so nothing publishes.
    prepared: Result<Option<PreparedRows<CellInput, RowKey, ColumnKey>>, TableDataError>,
    settlers: RowSettlers,
}

/// A rows job's settlers: `committed` settle with the job's commit, and
/// `rejected` (a replace with a repeated key) carry their own error.
#[derive(Default)]
struct RowSettlers {
    committed: Vec<IntentSettler>,
    rejected: Vec<(IntentSettler, TableDataError)>,
}

impl RowSettlers {
    fn settle(self) {
        for settler in self.committed {
            settler.settle(IntentState::Committed);
        }
        for (settler, error) in self.rejected {
            settler.settle(IntentState::Rejected { error });
        }
    }

    /// The job failed as a whole: every intent it would commit rejects.
    fn reject_all(self, error: &TableDataError) {
        for settler in self.committed {
            settler.settle(IntentState::Rejected {
                error: error.clone(),
            });
        }
        for (settler, error) in self.rejected {
            settler.settle(IntentState::Rejected { error });
        }
    }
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
    let mut superseded = Vec::new();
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
        // Drain: run jobs until no query intent and no row intent waits. A
        // wake that lands during the drain is consumed by it.
        loop {
            #[cfg(feature = "test-introspection")]
            if !worker_dequeue.wait(&cancellation).await {
                return;
            }
            wake.mark_unchanged();
            release_superseded(&mut superseded, &blocking);
            let Some(source) = inner.upgrade() else {
                return;
            };
            let Some(job) = capture_job(&source) else {
                break;
            };
            drop(source);
            let serial = job.query_serial();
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
                Ok(computed) => superseded.extend(commit_job(&source, computed)),
                // A rows job's settlers dropped while it unwound, so each of
                // its intents settled `Rejected`; its rows never reached the
                // store. A query job rolls the desired query back.
                Err(error) if error.is_panic() => {
                    if let Some(serial) = serial {
                        abandon_desired(
                            &source,
                            serial,
                            TableDataError::invalid(
                                "a sort comparator or filter predicate panicked",
                            ),
                        );
                    }
                }
                // The runtime is shutting down.
                Err(_) => return,
            }
        }
    }
}

/// Drop, on the blocking pool, the superseded snapshots that only the
/// worker still holds, and keep the others. Whoever drops a snapshot last
/// frees the rows no newer store shares: every row after a replace
/// (O(rows)), the copied paths after edits. A table drops the snapshot it
/// laid out on its next layout, after the commit that superseded it, so the
/// worker keeps each superseded snapshot until the table has let go, and
/// that free never runs on the UI thread while the worker runs. The worker
/// calls this on each pass over its queue (each wake, and after each job
/// within a drain), so a kept snapshot is released on the first pass after
/// its other holders dropped it; an intent that commits at admission sends
/// no wake. Once the worker stops, its kept snapshots drop with its task,
/// and a table that still holds one then frees it.
fn release_superseded<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    superseded: &mut Vec<Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>>,
    blocking: &Handle,
) where
    CellInput: Send + Sync + 'static,
{
    if superseded
        .iter()
        .all(|snapshot| Arc::strong_count(snapshot) > 1)
    {
        return;
    }
    let released: Vec<_> = superseded
        .extract_if(.., |snapshot| Arc::strong_count(snapshot) == 1)
        .collect();
    drop(blocking.spawn_blocking(move || drop(released)));
}

/// The next job: the newest desired query first (its intent's latency is
/// the user's), else every pending row intent at once.
pub(super) fn capture_job<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &DataInner<CellInput, RowKey, ColumnKey>,
) -> Option<Job<CellInput, RowKey, ColumnKey>>
where
    CellInput: Send + Sync + 'static,
{
    let query = {
        let ledger = source.intents.lock();
        (!ledger.is_settled()).then(|| (ledger.desired_serial, ledger.desired.clone()))
    };
    if let Some((serial, config)) = query {
        match comparators_for(&config, &source.comparators) {
            Ok(comparators) => {
                return Some(Job::Query(QueryJob {
                    serial,
                    config,
                    base: source.snapshot.load_full(),
                    comparators,
                }));
            }
            Err(error) => abandon_desired(source, serial, error),
        }
    }
    let rows = {
        let mut ledger = source.intents.lock();
        if ledger.rows.is_empty() {
            return None;
        }
        std::mem::take(&mut ledger.rows)
    };
    let base = source.snapshot.load_full();
    match comparators_for(&base.query, &source.comparators) {
        Ok(comparators) => Some(Job::Rows(RowsJob {
            base,
            rows,
            comparators,
            row_key: source.row_key.clone(),
        })),
        // The committed query passed admission and comparators are never
        // unregistered, so this does not happen; if it did, the row intents
        // must not wait for ever.
        Err(error) => {
            rows.reject(&error);
            None
        }
    }
}

/// Every O(rows) step of a job runs here, on the blocking pool: the commit
/// holds `mutation`, which the UI thread takes on every query admission.
pub(super) fn compute_job<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    job: Job<CellInput, RowKey, ColumnKey>,
) -> Computed<CellInput, RowKey, ColumnKey>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    match job {
        Job::Query(job) => Computed::Query(compute_query(job)),
        Job::Rows(job) => Computed::Rows(compute_rows(job)),
    }
}

fn compute_query<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    job: QueryJob<CellInput, RowKey, ColumnKey>,
) -> ComputedJob<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    let computed = compute_display_for(&job.base.rows, &job.config, &job.comparators);
    let prepared = prepare_query(&job.base, &job.config, computed);
    ComputedJob {
        serial: job.serial,
        config: job.config,
        base: job.base,
        prepared,
    }
}

/// Apply the captured row intents to a clone of the committed store (O(1)
/// to clone), then recompute the committed query after a replace, or patch
/// it for edits alone.
fn compute_rows<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    job: RowsJob<CellInput, RowKey, ColumnKey>,
) -> ComputedRows<CellInput, RowKey, ColumnKey>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    let RowsJob {
        base,
        rows:
            PendingRows {
                replace,
                batches,
                retired,
                retired_edits,
            },
        comparators,
        row_key,
    } = job;
    // Superseded payloads drop here, off the admitting thread.
    drop(retired);
    drop(retired_edits);
    let mut settlers = RowSettlers::default();
    let mut replaced = None;
    if let Some(PendingReplace { settler, rows }) = replace {
        match replacement_store(rows, row_key.as_ref()) {
            Ok(store) => {
                replaced = Some(store);
                settlers.committed.push(settler);
            }
            Err(error) => settlers.rejected.push((settler, error)),
        }
    }
    let edits = coalesce_edits(batches.into_iter().flat_map(|batch| {
        settlers.committed.push(batch.settler);
        batch.edits
    }));
    let rebuilt = replaced.is_some();
    let mut store = replaced.unwrap_or_else(|| base.rows.clone());
    let changes = apply_edits(&mut store, edits);
    let prepared = if rebuilt {
        prepare_replacement(&base, store, &comparators)
    } else if changes.is_empty() {
        Ok(None)
    } else {
        patch_display(&base, store, &changes, &comparators)
    };
    ComputedRows {
        base,
        prepared,
        settlers,
    }
}

/// One edit per key, the newest winning, in the order each key was first
/// edited. O(edits).
fn coalesce_edits<CellInput, RowKey: TableKey>(
    edits: impl Iterator<Item = RowEdit<CellInput, RowKey>>,
) -> Vec<RowEdit<CellInput, RowKey>> {
    let mut coalesced: Vec<RowEdit<CellInput, RowKey>> = Vec::new();
    let mut index: FxHashMap<RowKey, usize> = FxHashMap::default();
    for (key, edit) in edits {
        if let Some(&at) = index.get(&key) {
            coalesced[at].1 = edit;
        } else {
            index.insert(key.clone(), coalesced.len());
            coalesced.push((key, edit));
        }
    }
    coalesced
}

/// Apply `edits` to `store`: every upsert, then every remove, so a slot
/// freed here is never reused in the same job. An upsert of the value the
/// row already holds changes nothing. O(edits · log n).
fn apply_edits<CellInput: PartialEq, RowKey: TableKey>(
    store: &mut RowStore<CellInput, RowKey>,
    edits: Vec<RowEdit<CellInput, RowKey>>,
) -> RowChanges {
    let mut changes = RowChanges::default();
    let mut removes = Vec::new();
    for (key, edit) in edits {
        let Some(value) = edit else {
            removes.push(key);
            continue;
        };
        match store.upsert(key, value) {
            Some(Upserted::Updated { storage }) => changes.updated.push(storage),
            Some(Upserted::Inserted { storage }) => changes.inserted.push(storage),
            None => {}
        }
    }
    for key in removes {
        if let Some(storage) = store.remove(&key) {
            changes.removed.push(storage);
        }
    }
    changes
}

/// A replace's store: its rows in order, keyed by the caller or projected.
fn replacement_store<CellInput, RowKey: TableKey>(
    rows: Replacement<CellInput, RowKey>,
    row_key: Option<&InMemoryRowKey<CellInput, RowKey>>,
) -> Result<RowStore<CellInput, RowKey>, TableDataError> {
    match rows {
        Replacement::Keyed(rows) => RowStore::from_rows(rows),
        Replacement::Projected(rows) => {
            let row_key = row_key.ok_or_else(|| {
                TableDataError::invalid("replace_rows requires a source constructed with from_rows")
            })?;
            RowStore::from_rows(rows.into_iter().map(|row| (row_key(&row), row)))
        }
    }
}

/// Commit a computed job. Returns the snapshot the commit superseded, so the
/// caller decides where it drops (the worker: [`release_superseded`]);
/// `None` when nothing was stored.
pub(super) fn commit_job<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &DataInner<CellInput, RowKey, ColumnKey>,
    computed: Computed<CellInput, RowKey, ColumnKey>,
) -> Option<Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    match computed {
        Computed::Query(job) => commit_query(source, job),
        Computed::Rows(job) => commit_rows(source, job),
    }
}

fn same_rows<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>(
    left: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
    right: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
) -> bool {
    left.rows.same_version(&right.rows)
}

fn commit_query<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &DataInner<CellInput, RowKey, ColumnKey>,
    job: ComputedJob<CellInput, RowKey, ColumnKey>,
) -> Option<Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    // Under `mutation`: pointer checks, revision arithmetic, one store, the
    // sequence bump and the settle. No pass over rows (`compute_query` did
    // it).
    let mutation_guard = source.mutation.lock();
    let current = source.snapshot.load_full();
    let mut ledger = source.intents.lock();
    // Already committed (at admission), a newer intent arrived, newer rows,
    // or another query array than the one the shift was measured against:
    // the drain loop captures again. The last two cannot fail while jobs run
    // one at a time (only a job's commit stores new rows or a new
    // `query_display`); they make the off-lock shift valid by construction.
    if ledger.committed_serial >= job.serial
        || ledger.desired_serial != job.serial
        || !same_rows(&current, &job.base)
        || !Arc::ptr_eq(&current.query_display, &job.base.query_display)
    {
        return None;
    }
    let commit = match prepare_query_commit(&current, &job.config, job.prepared) {
        Ok(commit) => commit,
        Err(error) => {
            let settler = ledger.roll_back(current.query.clone());
            drop(ledger);
            drop(mutation_guard);
            reject(settler, error);
            return None;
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
            return None;
        }
    };
    source.snapshot.store(Arc::new(InMemoryDataSnapshot {
        rows: current.rows.clone(),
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
    Some(current)
}

fn commit_rows<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &DataInner<CellInput, RowKey, ColumnKey>,
    job: ComputedRows<CellInput, RowKey, ColumnKey>,
) -> Option<Arc<InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>>>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    let ComputedRows {
        base,
        prepared,
        settlers,
    } = job;
    let prepared = match prepared {
        Ok(Some(prepared)) => prepared,
        // The intents change nothing: they commit and nothing publishes.
        Ok(None) => {
            settlers.settle();
            return None;
        }
        Err(error) => {
            settlers.reject_all(&error);
            return None;
        }
    };
    // Under `mutation`: revision arithmetic, one store and the sequence
    // bump; `compute_rows` built the store, the arrays and the kind.
    // `current` and `base` hold the old snapshot until after unlock, so its
    // rows never drop under the lock; the caller gets `current`.
    let mutation_guard = source.mutation.lock();
    let current = source.snapshot.load_full();
    // Only the worker writes rows and the query, one job at a time (the
    // inline drain runs only while the worker is paused), and `refresh`
    // keeps both: what this job read is still current. The check stays in
    // release builds (two O(1) compares): if a second writer ever stored a
    // snapshot, this job's edits were consumed and cannot be captured again,
    // so it rejects its intents rather than overwrite the newer rows.
    let unchanged =
        same_rows(&current, &base) && Arc::ptr_eq(&current.query_display, &base.query_display);
    debug_assert!(unchanged, "a rows job's base changed under it");
    if !unchanged {
        drop(mutation_guard);
        tracing::warn!(
            target: "kui_table::in_memory",
            "a rows job's base changed under it; its intents are rejected"
        );
        settlers.reject_all(&TableDataError::invalid("rows changed under a rows job"));
        return None;
    }
    let mut sequence = source.sequence.lock();
    let next = prepared
        .bumps
        .apply(current.revisions, current.demand_generation)
        .and_then(|(revisions, generation)| {
            Ok((
                revisions,
                generation,
                checked_next(*sequence, "data change sequence")?,
            ))
        });
    let (revisions, demand_generation, next_sequence) = match next {
        Ok(next) => next,
        Err(error) => {
            drop(sequence);
            drop(mutation_guard);
            settlers.reject_all(&error);
            return None;
        }
    };
    source.snapshot.store(Arc::new(InMemoryDataSnapshot {
        rows: prepared.rows,
        display: prepared.display,
        query_display: prepared.query_display,
        revisions,
        demand_generation,
        committed: prepared.committed,
        query: current.query.clone(),
    }));
    *sequence = next_sequence;
    drop(sequence);
    let change = TableChangeSet::Data(DataChangeSet {
        sequence: next_sequence,
        revisions,
        kind: prepared.kind,
    });
    source
        .changes
        .publish_after_unlock_with(change, mutation_guard, move || settlers.settle());
    Some(current)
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
