use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::ops::Bound::{Excluded, Unbounded};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use kui::composites::{AxisRange, CellRange, TableIndex};
use kui::lifecycle::RuntimeContext;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use super::cache::{CacheInsert, CacheInsertCursor, TileCache};
#[cfg(feature = "bench-internals")]
use super::completion_gate::{GateCompletionSignal, WorkerCompletionGate};
use super::diagnostics::AtomicTiledSourceDiagnostics;
use super::persistent::{PersistentHashMap, PersistentOrderedMap, hash_map, ordered_map};
use super::request::{
    DemandPlanningCursor, LoadedBatchValidationCursor, LoadedBatchValidationProgress, LoadedTile,
    PlannedRequest, TileCacheKey, TileRequest, TileRequestBatch, ValidatedTile, priority_rank,
};
use super::snapshot::{
    BudgetIndexBuildCursor, MaterialDiffCursor, MaterialDiffProgress, SnapshotTxn, TiledSnapshot,
};
use super::{
    AdmittedRetry, ChangeBroadcaster, ChangedColumns, DataChangeKind, DataChangeSet, DataRevisions,
    DemandPriority, JitterSource, RetryAdmissionGuard, TableChangeSet, TableClock, TableDataError,
    TableErrorKind, TableKey, TableLoadState, TableTileLoader, TableViewportDemand,
    TiledSourceConfig,
};
use crate::source::{IntentSettler, IntentState};

type BatchLoadResult<CellInput, RowKey, ColumnKey> =
    Result<Vec<LoadedTile<CellInput, RowKey, ColumnKey>>, TableDataError>;

pub(super) struct DemandUpdate<ColumnKey> {
    pub(super) lease_id: u64,
    pub(super) demand: Option<Arc<TableViewportDemand<ColumnKey>>>,
    pub(super) released: bool,
}

pub(super) enum WorkerCommand<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    Demand(DemandUpdate<ColumnKey>),
    Refresh(IntentSettler),
    Retry(AdmittedRetry<ColumnKey>, IntentSettler),
    BatchFinished(BatchCompletion<CellInput, RowKey, ColumnKey>),
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    InstallPreparedCompletionGate {
        entered: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
        completed: tokio::sync::oneshot::Sender<()>,
        installed: tokio::sync::oneshot::Sender<bool>,
    },
    #[cfg(feature = "test-introspection")]
    BlockForTest {
        entered: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
    },
    #[cfg(feature = "test-introspection")]
    InstallActiveMutationBarrierForTest {
        after_steps: u64,
        entered: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
        armed: tokio::sync::oneshot::Sender<()>,
    },
    #[cfg(feature = "test-introspection")]
    SetNextAttemptForTest {
        next: Option<u64>,
        done: tokio::sync::oneshot::Sender<()>,
    },
    #[cfg(feature = "test-introspection")]
    InspectForTest {
        respond: tokio::sync::oneshot::Sender<super::TiledWorkerMetadataForTest>,
    },
}

pub(super) struct BatchCompletion<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    requests: Arc<Vec<TileRequest<ColumnKey>>>,
    result: BatchLoadResult<CellInput, RowKey, ColumnKey>,
    permit: OwnedSemaphorePermit,
    policy_revision: Arc<()>,
    manual_retry_owner: Option<Arc<()>>,
}

enum CompletionPhase {
    Account,
    FilterCurrent,
    PrepareValidation,
    ValidateLoaded,
    ApplyValidated,
    ApplyError,
    CleanupAttempts,
    Release,
    DrainQueued,
    DrainQueuedKeys,
    CleanupStaleQueuedBatch,
    Complete,
}

struct CompletionWork<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    requests: Arc<Vec<TileRequest<ColumnKey>>>,
    result: Option<BatchLoadResult<CellInput, RowKey, ColumnKey>>,
    permit: Option<OwnedSemaphorePermit>,
    cursor: usize,
    current_requests: Vec<TileRequest<ColumnKey>>,
    current_original_positions: Vec<usize>,
    validation: Option<LoadedBatchValidationCursor<CellInput, RowKey, ColumnKey>>,
    policy_revision: Arc<()>,
    apply: Option<CompletionApply<CellInput, RowKey, ColumnKey>>,
    error_apply: Option<ErrorApply<CellInput, RowKey, ColumnKey>>,
    manual_retry_owner: Option<Arc<()>>,
    draining_queued_batch: Option<QueuedBatch<ColumnKey>>,
    phase: CompletionPhase,
    /// Prevent an immediate rearm from pausing this same completion twice.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    passed_prepared_completion_gate: bool,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    prepared_completion_completed: Option<tokio::sync::oneshot::Sender<()>>,
    #[cfg(feature = "bench-internals")]
    tile_completion_signal: Option<GateCompletionSignal>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CompletionApplyPhase {
    SelectTile,
    AdmitTile,
    ApplyEvictions,
    RecoverBudgetFailures,
    RebuildCanonical,
    ApplyTileSnapshot,
    RecomputePins,
    RebuildSnapshot,
    FinishSnapshot,
    CompareMaterial,
    WaitingForPlanning,
    Install,
    Complete,
}

struct CompletionApply<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    phase: CompletionApplyPhase,
    validated: Arc<[ValidatedTile<CellInput, RowKey, ColumnKey>]>,
    validated_cursor: usize,
    current_tile: Option<ValidatedTile<CellInput, RowKey, ColumnKey>>,
    cache_cursor: Option<CacheInsertCursor<CellInput, RowKey, ColumnKey>>,
    insertion: Option<CacheInsert<CellInput, RowKey, ColumnKey>>,
    evictions: VecDeque<Arc<super::snapshot::TilePayload<CellInput, RowKey, ColumnKey>>>,
    affected_rows: VecDeque<(u64, u64)>,
    affected_row_set: FxHashSet<(u64, u64)>,
    canonical_cursor: Option<CanonicalRebuildCursor<CellInput, RowKey, ColumnKey>>,
    cache: TileCache<CellInput, RowKey, ColumnKey>,
    canonical_rows: PersistentHashMap<(u64, u64), Arc<[Option<RowKey>]>>,
    metadata: MetadataRoots<ColumnKey>,
    base_metadata: Arc<MetadataRoots<ColumnKey>>,
    base_snapshot: Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>,
    transaction: Option<SnapshotTxn<CellInput, RowKey, ColumnKey>>,
    candidate_snapshot: Option<Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>>,
    damage: CompletionDamage<ColumnKey>,
    material_diff: MaterialDiffCursor,
    material_changed: bool,
    desired: Arc<FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>>,
    desired_order: Arc<Vec<TileCacheKey<ColumnKey>>>,
    stale_origin_pins: Arc<FxHashMap<TileCacheKey<ColumnKey>, DemandPriority>>,
    policy_revision: Arc<()>,
    next_stale_origin_pins: FxHashMap<TileCacheKey<ColumnKey>, DemandPriority>,
    pin_cursor: usize,
    reserved_transition: Option<(u64, DataRevisions)>,
    eviction_count: u64,
    budget_rejection_count: u64,
    recover_budget_failures: bool,
    recovery_cursor: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ErrorApplyPhase {
    ProcessRequest,
    RebuildSnapshot,
    FinishSnapshot,
    CompareMaterial,
    WaitingForPlanning,
    Install,
    Complete,
}

struct ErrorApply<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    phase: ErrorApplyPhase,
    requests: Arc<Vec<TileRequest<ColumnKey>>>,
    error: TableDataError,
    cursor: usize,
    retry_origin: Option<Instant>,
    retry_samples: Vec<Option<f64>>,
    metadata: MetadataRoots<ColumnKey>,
    base_metadata: Arc<MetadataRoots<ColumnKey>>,
    base_snapshot: Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>,
    transaction: Option<SnapshotTxn<CellInput, RowKey, ColumnKey>>,
    candidate_snapshot: Option<Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>>,
    damage: CompletionDamage<ColumnKey>,
    material_diff: MaterialDiffCursor,
    material_changed: bool,
    desired: Arc<FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>>,
    stale_origin_pins: Arc<FxHashMap<TileCacheKey<ColumnKey>, DemandPriority>>,
    policy_revision: Arc<()>,
    reserved_transition: Option<(u64, DataRevisions)>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CanonicalRebuildPhase {
    SelectPayload,
    InitializeRows,
    MergeRows,
    Finish,
    Complete,
}

struct CanonicalRebuildCursor<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    identity: (u64, u64),
    phase: CanonicalRebuildPhase,
    after_attempt: Option<u64>,
    current_payload: Option<Arc<super::snapshot::TilePayload<CellInput, RowKey, ColumnKey>>>,
    rows: Vec<Option<RowKey>>,
    target_len: usize,
    row: usize,
    found_payload: bool,
}

pub(super) struct WorkerDependencies<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    pub(super) row_count: TableIndex,
    pub(super) data_generation: u64,
    pub(super) config: Arc<TiledSourceConfig>,
    pub(super) runtime: RuntimeContext,
    pub(super) loader: Arc<dyn TableTileLoader<CellInput, RowKey, ColumnKey>>,
    pub(super) clock: Arc<dyn TableClock>,
    pub(super) jitter: Arc<dyn JitterSource>,
    pub(super) command_tx: mpsc::Sender<WorkerCommand<CellInput, RowKey, ColumnKey>>,
    pub(super) command_rx: mpsc::Receiver<WorkerCommand<CellInput, RowKey, ColumnKey>>,
    pub(super) diagnostics: Arc<AtomicTiledSourceDiagnostics>,
    pub(super) source_cancel: CancellationToken,
    pub(super) terminal: Arc<AtomicBool>,
    pub(super) snapshot: Arc<ArcSwap<TiledSnapshot<CellInput, RowKey, ColumnKey>>>,
    pub(super) changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    pub(super) revisions: DataRevisions,
    #[cfg(feature = "bench-internals")]
    pub(super) tile_completion_gate: WorkerCompletionGate,
}

struct ActiveBatch<ColumnKey> {
    requests: Arc<Vec<TileRequest<ColumnKey>>>,
    cancellation: CancellationToken,
    manual_retry_owner: Option<Arc<()>>,
}

struct QueuedBatch<ColumnKey> {
    planned: Vec<PlannedRequest<ColumnKey>>,
    policy_revision: Arc<()>,
    manual_retry_owner: Option<Arc<()>>,
    automatic_retry: Option<(TileCacheKey<ColumnKey>, u64)>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum BatchStartPhase {
    ReserveAttempts,
    SealRequests,
    PrepareMetadata,
    CommitAttempts,
    RebaseAttempts,
    InstallAttempts,
    ActivateManualRetry,
    Spawn,
    CancelCleanup,
    Complete,
}

struct BatchStartCursor<ColumnKey: TableKey> {
    phase: BatchStartPhase,
    planned: std::vec::IntoIter<PlannedRequest<ColumnKey>>,
    batch_len: usize,
    requests: Vec<TileRequest<ColumnKey>>,
    cursor: usize,
    first_attempt: Option<u64>,
    permit: Option<OwnedSemaphorePermit>,
    policy_revision: Arc<()>,
    manual_retry_owner: Option<Arc<()>>,
    automatic_retry: Option<(TileCacheKey<ColumnKey>, u64)>,
    base_metadata: Option<Arc<MetadataRoots<ColumnKey>>>,
    metadata: Option<MetadataRoots<ColumnKey>>,
    attempts_installed: bool,
}

impl<ColumnKey: TableKey> BatchStartCursor<ColumnKey> {
    fn new(
        planned: Vec<PlannedRequest<ColumnKey>>,
        permit: OwnedSemaphorePermit,
        policy_revision: Arc<()>,
        manual_retry_owner: Option<Arc<()>>,
        automatic_retry: Option<(TileCacheKey<ColumnKey>, u64)>,
    ) -> Self {
        let batch_len = planned.len();
        let requests = Vec::with_capacity(batch_len);
        Self {
            phase: BatchStartPhase::ReserveAttempts,
            planned: planned.into_iter(),
            batch_len,
            requests,
            cursor: 0,
            first_attempt: None,
            permit: Some(permit),
            policy_revision,
            manual_retry_owner,
            automatic_retry,
            base_metadata: None,
            metadata: None,
            attempts_installed: false,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AdmissionPhase {
    FilterQueued,
    PrepareManualMetadata,
    CommitManualMetadata,
    InstallManualMetadata,
    RebaseManualMetadata,
    DrainCoveredQueued,
    FinishTarget,
    MarkQueued,
    UnmarkQueuedForStart,
    CancelCleanup,
    Complete,
}

enum AdmissionTarget {
    Start(Option<OwnedSemaphorePermit>),
    Queue,
}

struct AdmissionCursor<ColumnKey: TableKey> {
    phase: AdmissionPhase,
    planned: std::vec::IntoIter<PlannedRequest<ColumnKey>>,
    retained: Vec<PlannedRequest<ColumnKey>>,
    target: AdmissionTarget,
    policy_revision: Arc<()>,
    manual_retry_owner: Option<Arc<()>>,
    member: usize,
    manual_input: VecDeque<PlannedRequest<ColumnKey>>,
    manual_output: Vec<PlannedRequest<ColumnKey>>,
    covered_queued: VecDeque<PlannedRequest<ColumnKey>>,
    covered_output: Vec<PlannedRequest<ColumnKey>>,
    base_metadata: Option<Arc<MetadataRoots<ColumnKey>>>,
    metadata: Option<MetadataRoots<ColumnKey>>,
    manual_metadata_installed: bool,
    automatic_retry: Option<(TileCacheKey<ColumnKey>, u64)>,
    automatic_covered_by_queue: bool,
    new_retry_count: usize,
    promotion_permit: Option<OwnedSemaphorePermit>,
}

impl<ColumnKey: TableKey> AdmissionCursor<ColumnKey> {
    fn new(
        batch: Vec<PlannedRequest<ColumnKey>>,
        target: AdmissionTarget,
        policy_revision: Arc<()>,
        manual_retry_owner: Option<Arc<()>>,
        automatic_retry: Option<(TileCacheKey<ColumnKey>, u64)>,
    ) -> Self {
        let batch_len = batch.len();
        Self {
            phase: AdmissionPhase::FilterQueued,
            planned: batch.into_iter(),
            retained: Vec::with_capacity(batch_len),
            target,
            policy_revision,
            manual_retry_owner,
            member: 0,
            manual_input: VecDeque::new(),
            manual_output: Vec::new(),
            covered_queued: VecDeque::new(),
            covered_output: Vec::new(),
            base_metadata: None,
            metadata: None,
            manual_metadata_installed: false,
            automatic_retry,
            automatic_covered_by_queue: false,
            new_retry_count: 0,
            promotion_permit: None,
        }
    }

    fn member_count(&self) -> usize {
        self.planned
            .as_slice()
            .len()
            .saturating_add(self.retained.len())
            .saturating_add(self.manual_input.len())
            .saturating_add(self.manual_output.len())
            .saturating_add(self.covered_queued.len())
            .saturating_add(self.covered_output.len())
    }
}

struct RetiredQueueCursor<ColumnKey> {
    batches: VecDeque<QueuedBatch<ColumnKey>>,
    current: Option<std::vec::IntoIter<PlannedRequest<ColumnKey>>>,
    current_manual_retry_owner: Option<Arc<()>>,
    keys: FxHashSet<TileCacheKey<ColumnKey>>,
}

enum RetiredQueueProgress<ColumnKey> {
    Pending,
    Key {
        key: TileCacheKey<ColumnKey>,
        manual_retry_owner: Option<Arc<()>>,
    },
    Complete,
}

impl<ColumnKey: TableKey> RetiredQueueCursor<ColumnKey> {
    fn new(
        batches: VecDeque<QueuedBatch<ColumnKey>>,
        keys: FxHashSet<TileCacheKey<ColumnKey>>,
    ) -> Self {
        Self {
            batches,
            current: None,
            current_manual_retry_owner: None,
            keys,
        }
    }

    fn advance(&mut self) -> RetiredQueueProgress<ColumnKey> {
        if let Some(current) = self.current.as_mut() {
            if let Some(request) = current.next() {
                self.keys.remove(&request.key);
                return RetiredQueueProgress::Key {
                    key: request.key,
                    manual_retry_owner: self.current_manual_retry_owner.as_ref().map(Arc::clone),
                };
            }
            self.current = None;
            self.current_manual_retry_owner = None;
            return RetiredQueueProgress::Pending;
        }
        if let Some(batch) = self.batches.pop_front() {
            self.current = Some(batch.planned.into_iter());
            self.current_manual_retry_owner = batch.manual_retry_owner;
            return RetiredQueueProgress::Pending;
        }
        if let Some(key) = self.keys.iter().next().cloned() {
            self.keys.remove(&key);
            return RetiredQueueProgress::Pending;
        }
        RetiredQueueProgress::Complete
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ManualRetryPhase {
    WaitForPlanning,
    BuildRows,
    MergeRows,
    BuildColumns,
    ScanDesired,
    DrainColumnIndex,
    SubmitBatch,
    CleanupRejected,
    CancelCleanup,
    Complete,
}

enum ManualRetryColumns<ColumnKey> {
    All,
    Keys {
        input: std::vec::IntoIter<ColumnKey>,
        indexed: FxHashSet<ColumnKey>,
    },
}

struct ManualRetryCursor<ColumnKey> {
    phase: ManualRetryPhase,
    _admission: RetryAdmissionGuard,
    manual_retry_owner: Arc<()>,
    data_generation: u64,
    rows_input: std::vec::IntoIter<AxisRange>,
    row_intervals: BTreeMap<u64, u64>,
    current_row: Option<(u64, u64)>,
    rows: Vec<AxisRange>,
    columns: ManualRetryColumns<ColumnKey>,
    desired: Arc<FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>>,
    desired_order: Arc<Vec<TileCacheKey<ColumnKey>>>,
    policy_revision: Arc<()>,
    target_policy_revision: Arc<()>,
    cursor: usize,
    current_planned: Option<PlannedRequest<ColumnKey>>,
    current_column: usize,
    batch: Vec<PlannedRequest<ColumnKey>>,
    pending: Option<PlannedRequest<ColumnKey>>,
    rejected_cleanup: Option<std::vec::IntoIter<PlannedRequest<ColumnKey>>>,
    scan_complete: bool,
}

impl<ColumnKey: TableKey> ManualRetryCursor<ColumnKey> {
    fn new(
        admitted: AdmittedRetry<ColumnKey>,
        desired: Arc<FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>>,
        desired_order: Arc<Vec<TileCacheKey<ColumnKey>>>,
        policy_revision: Arc<()>,
        target_policy_revision: Arc<()>,
        wait_for_planning: bool,
    ) -> Self {
        let AdmittedRetry { request, admission } = admitted;
        let super::TableRetryRequest {
            token: _,
            data_generation,
            rows,
            columns,
        } = request;
        let columns = match columns {
            ChangedColumns::All => ManualRetryColumns::All,
            ChangedColumns::Keys(keys) => ManualRetryColumns::Keys {
                input: keys.into_vec().into_iter(),
                indexed: FxHashSet::default(),
            },
        };
        Self {
            phase: if wait_for_planning {
                ManualRetryPhase::WaitForPlanning
            } else {
                ManualRetryPhase::BuildRows
            },
            _admission: admission,
            manual_retry_owner: Arc::new(()),
            data_generation,
            rows_input: rows.into_vec().into_iter(),
            row_intervals: BTreeMap::new(),
            current_row: None,
            rows: Vec::new(),
            columns,
            desired,
            desired_order,
            policy_revision,
            target_policy_revision,
            cursor: 0,
            current_planned: None,
            current_column: 0,
            batch: Vec::new(),
            pending: None,
            rejected_cleanup: None,
            scan_complete: false,
        }
    }

    fn row_matches(&self, rows: AxisRange) -> bool {
        let candidate = self
            .rows
            .partition_point(|range| range.start() < rows.end_exclusive());
        candidate > 0 && rows.start() < self.rows[candidate - 1].end_exclusive()
    }

    fn columns_are_all(&self) -> bool {
        matches!(&self.columns, ManualRetryColumns::All)
    }

    fn indexed_column_matches(&self, key: &ColumnKey) -> bool {
        match &self.columns {
            ManualRetryColumns::All => true,
            ManualRetryColumns::Keys { indexed, .. } => indexed.contains(key),
        }
    }

    fn drain_one_column_key(&mut self) -> bool {
        let ManualRetryColumns::Keys { indexed, .. } = &mut self.columns else {
            return false;
        };
        let Some(key) = indexed.iter().next().cloned() else {
            return false;
        };
        indexed.remove(&key);
        true
    }
}

#[derive(Clone, Copy)]
struct ScheduledRetry {
    failed_attempt: u64,
    deadline: Instant,
}

#[derive(Clone)]
struct MetadataRoots<ColumnKey: TableKey> {
    latest_attempts: PersistentHashMap<TileCacheKey<ColumnKey>, u64>,
    retry_counts: PersistentHashMap<TileCacheKey<ColumnKey>, u32>,
    scheduled_retries: PersistentHashMap<TileCacheKey<ColumnKey>, ScheduledRetry>,
    retry_deadlines: PersistentOrderedMap<(Instant, u64), TileCacheKey<ColumnKey>>,
    deferred_retries: PersistentHashMap<TileCacheKey<ColumnKey>, (PlannedRequest<ColumnKey>, u64)>,
    manual_retry_keys: PersistentHashMap<TileCacheKey<ColumnKey>, Arc<()>>,
    failed_keys: PersistentHashMap<TileCacheKey<ColumnKey>, TableErrorKind>,
}

impl<ColumnKey: TableKey> MetadataRoots<ColumnKey> {
    fn new() -> Self {
        Self {
            latest_attempts: hash_map(),
            retry_counts: hash_map(),
            scheduled_retries: hash_map(),
            retry_deadlines: ordered_map(),
            deferred_retries: hash_map(),
            manual_retry_keys: hash_map(),
            failed_keys: hash_map(),
        }
    }
}

fn remove_scheduled_retry_roots<ColumnKey: TableKey>(
    metadata: &mut MetadataRoots<ColumnKey>,
    key: &TileCacheKey<ColumnKey>,
) -> bool {
    let Some(retry) = metadata.scheduled_retries.get(key).copied() else {
        return false;
    };
    metadata.scheduled_retries.remove_mut(key);
    metadata
        .retry_deadlines
        .remove_mut(&(retry.deadline, retry.failed_attempt));
    metadata.deferred_retries.remove_mut(key);
    true
}

fn remove_manual_retry_owner<ColumnKey: TableKey>(
    metadata: &mut MetadataRoots<ColumnKey>,
    key: &TileCacheKey<ColumnKey>,
    owner: &Arc<()>,
) -> bool {
    if !metadata
        .manual_retry_keys
        .get(key)
        .is_some_and(|current| Arc::ptr_eq(current, owner))
    {
        return false;
    }
    metadata.manual_retry_keys.remove_mut(key)
}

fn restore_retry_authorization_from_base<ColumnKey: TableKey>(
    candidate: &mut MetadataRoots<ColumnKey>,
    base: &MetadataRoots<ColumnKey>,
    key: &TileCacheKey<ColumnKey>,
) {
    if let Some(owner) = base.manual_retry_keys.get(key).cloned() {
        candidate.manual_retry_keys.insert_mut(key.clone(), owner);
    } else {
        candidate.manual_retry_keys.remove_mut(key);
    }
    if let Some(kind) = base.failed_keys.get(key).cloned() {
        candidate.failed_keys.insert_mut(key.clone(), kind);
    } else {
        candidate.failed_keys.remove_mut(key);
    }
    remove_scheduled_retry_roots(candidate, key);
    if let Some(retry) = base.scheduled_retries.get(key).copied() {
        candidate.scheduled_retries.insert_mut(key.clone(), retry);
        if let Some((request, failed_attempt)) = base.deferred_retries.get(key).cloned() {
            candidate
                .deferred_retries
                .insert_mut(key.clone(), (request, failed_attempt));
        } else {
            candidate
                .retry_deadlines
                .insert_mut((retry.deadline, retry.failed_attempt), key.clone());
        }
    }
}

type RetryWaitFuture = Pin<Box<dyn Future<Output = (Instant, u64)> + Send + 'static>>;

#[cfg(feature = "test-introspection")]
struct CompletionSendWaitGuard {
    diagnostics: Arc<AtomicTiledSourceDiagnostics>,
}

#[cfg(feature = "test-introspection")]
struct ActiveMutationBarrier {
    remaining: u64,
    triggered: bool,
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
struct PreparedCompletionGate {
    triggered: bool,
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
    completed: Option<tokio::sync::oneshot::Sender<()>>,
}

#[cfg(feature = "test-introspection")]
impl CompletionSendWaitGuard {
    fn new(diagnostics: Arc<AtomicTiledSourceDiagnostics>) -> Self {
        diagnostics
            .completion_send_waiters
            .fetch_add(1, Ordering::AcqRel);
        Self { diagnostics }
    }
}

#[cfg(feature = "test-introspection")]
impl Drop for CompletionSendWaitGuard {
    fn drop(&mut self) {
        let previous = self
            .diagnostics
            .completion_send_waiters
            .fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "completion send waiter counter underflow");
    }
}

struct PlannedDemandSet<ColumnKey> {
    next: FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>,
    order: Vec<TileCacheKey<ColumnKey>>,
    rejected_regions: Vec<CellRange>,
    rejected: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PlanningPhase {
    Visible,
    Overscan,
    Predicted,
    Complete,
}

impl PlanningPhase {
    const fn priority(self) -> Option<DemandPriority> {
        match self {
            Self::Visible => Some(DemandPriority::Visible),
            Self::Overscan => Some(DemandPriority::Overscan),
            Self::Predicted => Some(DemandPriority::Predicted),
            Self::Complete => None,
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Visible => Self::Overscan,
            Self::Overscan => Self::Predicted,
            Self::Predicted | Self::Complete => Self::Complete,
        }
    }
}

struct PlanningSession<ColumnKey> {
    phase: PlanningPhase,
    after_lease: Option<u64>,
    current_lease: Option<u64>,
    cursor: Option<DemandPlanningCursor<ColumnKey>>,
    visible_scratch: FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>,
    visible_order: VecDeque<TileCacheKey<ColumnKey>>,
    visible_finalize: Option<VisibleFinalize>,
    rejected_leases: FxHashSet<u64>,
    planned: PlannedDemandSet<ColumnKey>,
}

impl<ColumnKey> PlanningSession<ColumnKey> {
    fn new() -> Self {
        Self {
            phase: PlanningPhase::Visible,
            after_lease: None,
            current_lease: None,
            cursor: None,
            visible_scratch: FxHashMap::default(),
            visible_order: VecDeque::new(),
            visible_finalize: None,
            rejected_leases: FxHashSet::default(),
            planned: PlannedDemandSet {
                next: FxHashMap::default(),
                order: Vec::new(),
                rejected_regions: Vec::new(),
                rejected: false,
            },
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum VisibleFinalizePhase {
    Preflight,
    Decide,
    Promote,
    RejectRegions,
    RejectScratch,
    Complete,
}

struct VisibleFinalize {
    lease_id: u64,
    phase: VisibleFinalizePhase,
    cursor: usize,
    promoted: usize,
    rejected: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PlanningCommitPhase {
    DiffRemoved,
    DiffAdded,
    InspectDesired,
    CancelBatches,
    RebuildRows,
    FinishSnapshot,
    BuildBudgetIndex,
    CompareMaterial,
    Install,
    PruneMetadata,
    Schedule,
    Complete,
}

struct CancelBatchCursor<ColumnKey> {
    requests: Arc<Vec<TileRequest<ColumnKey>>>,
    cancellation: CancellationToken,
    member: usize,
    every_member_obsolete: bool,
    any_member_currently_visible: bool,
    any_member_started_visible: bool,
    preempted: bool,
    removing_attempts: bool,
    manual_retry_owner: Option<Arc<()>>,
}

/// A demand-plan commit whose every variable-size stage advances through an
/// explicit cursor. Until `Install`, `desired` and the published snapshot stay
/// untouched, so a newer mailbox command can discard this value atomically.
struct PlanningCommit<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    phase: PlanningCommitPhase,
    previous: Arc<FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>>,
    previous_order: Arc<Vec<TileCacheKey<ColumnKey>>>,
    next: Arc<FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>>,
    next_order: Arc<Vec<TileCacheKey<ColumnKey>>>,
    rejected_regions: Arc<Vec<CellRange>>,
    rejected: bool,
    cursor: usize,
    transaction: Option<SnapshotTxn<CellInput, RowKey, ColumnKey>>,
    base_snapshot: Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>,
    candidate_snapshot: Option<Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>>,
    budget_builder: Option<BudgetIndexBuildCursor>,
    touched_keys: Vec<TileCacheKey<ColumnKey>>,
    material_changed: bool,
    material_diff: MaterialDiffCursor,
    highest_waiting_rank: Option<u8>,
    cancel_after_batch: Option<u64>,
    cancel_batch: Option<CancelBatchCursor<ColumnKey>>,
    stale_origin_pins: FxHashMap<TileCacheKey<ColumnKey>, DemandPriority>,
    pending_batches: VecDeque<Vec<PlannedRequest<ColumnKey>>>,
}

struct CompletionDamage<ColumnKey> {
    rows: SmallVec<[AxisRange; 4]>,
    columns: SmallVec<[ColumnKey; 4]>,
    touched_keys: Vec<TileCacheKey<ColumnKey>>,
    touched_set: FxHashSet<TileCacheKey<ColumnKey>>,
    detailed: bool,
}

impl<ColumnKey: TableKey> CompletionDamage<ColumnKey> {
    fn new() -> Self {
        Self {
            rows: SmallVec::new(),
            columns: SmallVec::new(),
            touched_keys: Vec::new(),
            touched_set: FxHashSet::default(),
            detailed: true,
        }
    }

    fn record_key(&mut self, key: &TileCacheKey<ColumnKey>, rows: AxisRange) {
        if self.touched_set.insert(key.clone()) {
            self.touched_keys.push(key.clone());
        }
        if !self.rows.contains(&rows) {
            if self.rows.len() < 8 {
                self.rows.push(rows);
            } else {
                self.detailed = false;
            }
        }
        if key.columns.len() > 8 {
            self.detailed = false;
        } else {
            for (_, column) in key.columns.iter() {
                if !self.columns.contains(column) {
                    if self.columns.len() < 8 {
                        self.columns.push(column.clone());
                    } else {
                        self.detailed = false;
                    }
                }
            }
        }
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    CanonicalRebuildCursor<CellInput, RowKey, ColumnKey>
{
    fn new(identity: (u64, u64)) -> Self {
        Self {
            identity,
            phase: CanonicalRebuildPhase::SelectPayload,
            after_attempt: None,
            current_payload: None,
            rows: Vec::new(),
            target_len: 0,
            row: 0,
            found_payload: false,
        }
    }

    fn advance(
        &mut self,
        cache: &TileCache<CellInput, RowKey, ColumnKey>,
        canonical_rows: &mut PersistentHashMap<(u64, u64), Arc<[Option<RowKey>]>>,
    ) -> bool {
        match self.phase {
            CanonicalRebuildPhase::SelectPayload => {
                let Some((attempt, payload)) = cache.payload_for_row_after(
                    self.identity.0,
                    self.identity.1,
                    self.after_attempt,
                ) else {
                    self.phase = CanonicalRebuildPhase::Finish;
                    return false;
                };
                self.after_attempt = Some(attempt);
                self.target_len = payload.row_keys.len();
                self.current_payload = Some(payload);
                self.row = 0;
                if self.rows.is_empty() {
                    self.phase = CanonicalRebuildPhase::InitializeRows;
                } else {
                    debug_assert_eq!(self.rows.len(), self.target_len);
                    self.phase = CanonicalRebuildPhase::MergeRows;
                }
            }
            CanonicalRebuildPhase::InitializeRows => {
                if self.rows.len() < self.target_len {
                    self.rows.push(None);
                } else {
                    self.phase = CanonicalRebuildPhase::MergeRows;
                }
            }
            CanonicalRebuildPhase::MergeRows => {
                let payload = self
                    .current_payload
                    .as_ref()
                    .expect("canonical merge has a selected payload");
                let Some(state) = payload.row_keys.get(self.row) else {
                    self.found_payload = true;
                    self.current_payload = None;
                    self.phase = CanonicalRebuildPhase::SelectPayload;
                    return false;
                };
                let incoming = match state {
                    TableLoadState::Ready(key) | TableLoadState::Stale(key) => Some(key),
                    TableLoadState::Loading | TableLoadState::Empty | TableLoadState::Error(_) => {
                        None
                    }
                };
                let canonical = self
                    .rows
                    .get_mut(self.row)
                    .expect("canonical row vector was initialized incrementally");
                debug_assert!(
                    canonical
                        .as_ref()
                        .zip(incoming)
                        .is_none_or(|(existing, incoming)| existing == incoming),
                    "validated cache payloads keep canonical row identities"
                );
                if canonical.is_none() {
                    *canonical = incoming.cloned();
                }
                self.row += 1;
            }
            CanonicalRebuildPhase::Finish => {
                if self.found_payload {
                    canonical_rows.insert_mut(
                        self.identity,
                        Arc::<[Option<RowKey>]>::from(std::mem::take(&mut self.rows)),
                    );
                } else {
                    canonical_rows.remove_mut(&self.identity);
                }
                self.phase = CanonicalRebuildPhase::Complete;
                return true;
            }
            CanonicalRebuildPhase::Complete => return true,
        }
        false
    }
}

pub(super) struct Worker<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    row_count: TableIndex,
    data_generation: u64,
    config: Arc<TiledSourceConfig>,
    runtime: RuntimeContext,
    loader: Arc<dyn TableTileLoader<CellInput, RowKey, ColumnKey>>,
    clock: Arc<dyn TableClock>,
    jitter: Arc<dyn JitterSource>,
    command_tx: mpsc::Sender<WorkerCommand<CellInput, RowKey, ColumnKey>>,
    command_rx: mpsc::Receiver<WorkerCommand<CellInput, RowKey, ColumnKey>>,
    diagnostics: Arc<AtomicTiledSourceDiagnostics>,
    source_cancel: CancellationToken,
    terminal: Arc<AtomicBool>,
    semaphore: Arc<Semaphore>,
    live_leases: BTreeMap<u64, Arc<TableViewportDemand<ColumnKey>>>,
    completion: Option<CompletionWork<CellInput, RowKey, ColumnKey>>,
    pending_completions: VecDeque<BatchCompletion<CellInput, RowKey, ColumnKey>>,
    planning: Option<PlanningSession<ColumnKey>>,
    planning_commit: Option<PlanningCommit<CellInput, RowKey, ColumnKey>>,
    desired: Arc<FxHashMap<TileCacheKey<ColumnKey>, PlannedRequest<ColumnKey>>>,
    desired_order: Arc<Vec<TileCacheKey<ColumnKey>>>,
    desired_policy_revision: Arc<()>,
    stale_origin_pins: Arc<FxHashMap<TileCacheKey<ColumnKey>, DemandPriority>>,
    metadata: Arc<MetadataRoots<ColumnKey>>,
    manual_retries: VecDeque<ManualRetryCursor<ColumnKey>>,
    admissions: VecDeque<AdmissionCursor<ColumnKey>>,
    admission_start_slots: usize,
    admission_queue_slots: usize,
    batch_starts: VecDeque<BatchStartCursor<ColumnKey>>,
    active_batches: BTreeMap<u64, ActiveBatch<ColumnKey>>,
    queued: VecDeque<QueuedBatch<ColumnKey>>,
    queued_keys: FxHashSet<TileCacheKey<ColumnKey>>,
    retired_queues: VecDeque<RetiredQueueCursor<ColumnKey>>,
    next_attempt: Option<u64>,
    cache: TileCache<CellInput, RowKey, ColumnKey>,
    canonical_rows: PersistentHashMap<(u64, u64), Arc<[Option<RowKey>]>>,
    snapshot: Arc<ArcSwap<TiledSnapshot<CellInput, RowKey, ColumnKey>>>,
    changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    revisions: DataRevisions,
    change_sequence: u64,
    publication_exhausted: bool,
    retry_wait: Option<RetryWaitFuture>,
    retry_wait_identity: Option<(Instant, u64)>,
    deferred_retry_waiting_for_capacity: bool,
    command_burst: usize,
    /// Exact identity for worker-owned request/admission policy. Any command
    /// that can supersede an in-progress completion replaces this token, so a
    /// private completion candidate can fail closed at its single install
    /// point without observing partially updated policy.
    policy_revision: Arc<()>,
    #[cfg(feature = "test-introspection")]
    active_mutation_barrier: Option<ActiveMutationBarrier>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    prepared_completion_gate: Option<PreparedCompletionGate>,
    /// Declared after `completion`, so a held completion reports its end
    /// before the gate closes when the worker drops.
    #[cfg(feature = "bench-internals")]
    tile_completion_gate: WorkerCompletionGate,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Worker<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    pub(super) fn new(dependencies: WorkerDependencies<CellInput, RowKey, ColumnKey>) -> Self {
        let WorkerDependencies {
            row_count,
            data_generation,
            config,
            runtime,
            loader,
            clock,
            jitter,
            command_tx,
            command_rx,
            diagnostics,
            source_cancel,
            terminal,
            snapshot,
            changes,
            revisions,
            #[cfg(feature = "bench-internals")]
            tile_completion_gate,
        } = dependencies;
        let cache = TileCache::new(&config);
        let policy_revision = Arc::new(());
        Self {
            row_count,
            data_generation,
            semaphore: Arc::new(Semaphore::new(config.max_in_flight)),
            config,
            runtime,
            loader,
            clock,
            jitter,
            command_tx,
            command_rx,
            diagnostics,
            source_cancel,
            terminal,
            live_leases: BTreeMap::new(),
            completion: None,
            pending_completions: VecDeque::new(),
            planning: None,
            planning_commit: None,
            desired: Arc::new(FxHashMap::default()),
            desired_order: Arc::new(Vec::new()),
            desired_policy_revision: Arc::clone(&policy_revision),
            stale_origin_pins: Arc::new(FxHashMap::default()),
            metadata: Arc::new(MetadataRoots::new()),
            manual_retries: VecDeque::new(),
            admissions: VecDeque::new(),
            admission_start_slots: 0,
            admission_queue_slots: 0,
            batch_starts: VecDeque::new(),
            active_batches: BTreeMap::new(),
            queued: VecDeque::new(),
            queued_keys: FxHashSet::default(),
            retired_queues: VecDeque::new(),
            next_attempt: Some(1),
            cache,
            canonical_rows: hash_map(),
            snapshot,
            changes,
            revisions,
            change_sequence: 0,
            publication_exhausted: false,
            retry_wait: None,
            retry_wait_identity: None,
            deferred_retry_waiting_for_capacity: false,
            command_burst: 0,
            policy_revision,
            #[cfg(feature = "test-introspection")]
            active_mutation_barrier: None,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            prepared_completion_gate: None,
            #[cfg(feature = "bench-internals")]
            tile_completion_gate,
        }
    }

    fn mutate_metadata<Result>(
        &mut self,
        mutation: impl FnOnce(&mut MetadataRoots<ColumnKey>) -> Result,
    ) -> Result {
        let mut next = (*self.metadata).clone();
        let result = mutation(&mut next);
        self.metadata = Arc::new(next);
        result
    }

    fn release_canceled_manual_retry(&mut self, key: &TileCacheKey<ColumnKey>, owner: &Arc<()>) {
        let (released, removed_scheduled) = self.mutate_metadata(|metadata| {
            let owner_is_releasable = metadata
                .manual_retry_keys
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, owner));
            if !owner_is_releasable {
                return (false, false);
            }
            remove_manual_retry_owner(metadata, key, owner);
            metadata.failed_keys.remove_mut(key);
            (true, remove_scheduled_retry_roots(metadata, key))
        });
        if removed_scheduled {
            self.rearm_retry_wait();
        }
        if released {
            self.deferred_retry_waiting_for_capacity = false;
        }
    }

    /// Coordinates the biased mailbox and every resumable worker cursor; the
    /// branch order is the documented fairness and cancellation policy.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run(mut self, runtime_cancel: CancellationToken) -> Result<(), String> {
        loop {
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            if self
                .prepared_completion_gate
                .as_ref()
                .is_some_and(|gate| gate.triggered)
            {
                let gate = self
                    .prepared_completion_gate
                    .take()
                    .expect("triggered prepared-completion gate exists");
                let _ = gate.entered.send(());
                let stop = tokio::select! {
                    () = self.source_cancel.cancelled() => true,
                    () = runtime_cancel.cancelled() => true,
                    _ = gate.release => false,
                };
                if stop {
                    break;
                }
            }
            #[cfg(feature = "bench-internals")]
            if self.tile_completion_gate.is_triggered() {
                let stop = tokio::select! {
                    () = self.source_cancel.cancelled() => true,
                    () = runtime_cancel.cancelled() => true,
                    () = self.tile_completion_gate.enter_and_wait_for_release() => false,
                };
                if stop {
                    break;
                }
            }
            #[cfg(feature = "test-introspection")]
            if self
                .active_mutation_barrier
                .as_ref()
                .is_some_and(|barrier| barrier.triggered)
            {
                let barrier = self
                    .active_mutation_barrier
                    .take()
                    .expect("triggered active-mutation barrier exists");
                let _ = barrier.entered.send(());
                let stop = tokio::select! {
                    () = self.source_cancel.cancelled() => true,
                    () = runtime_cancel.cancelled() => true,
                    _ = barrier.release => false,
                };
                if stop {
                    break;
                }
            }
            let has_background = self.completion.is_some()
                || !self.pending_completions.is_empty()
                || !self.manual_retries.is_empty()
                || !self.admissions.is_empty()
                || !self.batch_starts.is_empty()
                || !self.retired_queues.is_empty()
                || self.planning.is_some()
                || self.planning_commit.is_some()
                || self.has_processable_deferred_retry()
                || self.retry_wait.is_some();
            if self.command_burst >= 8 && has_background {
                let stop = tokio::select! {
                    biased;
                    () = self.source_cancel.cancelled() => true,
                    () = runtime_cancel.cancelled() => true,
                    retry = wait_for_retry(&mut self.retry_wait) => {
                        self.handle_retry_deadline(retry);
                        self.command_burst = 0;
                        false
                    }
                    () = tokio::task::yield_now() => {
                        if self.completion.is_some()
                            || !self.pending_completions.is_empty()
                            || !self.manual_retries.is_empty()
                            || !self.admissions.is_empty()
                            || !self.batch_starts.is_empty()
                            || !self.retired_queues.is_empty()
                            || self.planning.is_some()
                            || self.planning_commit.is_some()
                        {
                            self.advance_worker_turn();
                        } else if self.has_processable_deferred_retry() {
                            self.process_deferred_retries();
                        }
                        false
                    }
                };
                if stop {
                    break;
                }
                self.command_burst = 0;
                self.assert_bounds();
                continue;
            }
            let command = if self.completion.is_some()
                || !self.pending_completions.is_empty()
                || !self.manual_retries.is_empty()
                || !self.admissions.is_empty()
                || !self.batch_starts.is_empty()
                || !self.retired_queues.is_empty()
                || self.planning.is_some()
                || self.planning_commit.is_some()
            {
                tokio::select! {
                    biased;
                    () = self.source_cancel.cancelled() => break,
                    () = runtime_cancel.cancelled() => break,
                    command = self.command_rx.recv() => {
                        let Some(command) = command else { break; };
                        command
                    }
                    retry = wait_for_retry(&mut self.retry_wait) => {
                        self.handle_retry_deadline(retry);
                        self.assert_bounds();
                        continue;
                    }
                    () = tokio::task::yield_now() => {
                        self.advance_worker_turn();
                        self.command_burst = 0;
                        self.assert_bounds();
                        continue;
                    }
                }
            } else if self.has_processable_deferred_retry() {
                tokio::select! {
                    biased;
                    () = self.source_cancel.cancelled() => break,
                    () = runtime_cancel.cancelled() => break,
                    command = self.command_rx.recv() => {
                        let Some(command) = command else { break; };
                        command
                    }
                    retry = wait_for_retry(&mut self.retry_wait) => {
                        self.handle_retry_deadline(retry);
                        self.command_burst = 0;
                        self.assert_bounds();
                        continue;
                    }
                    () = tokio::task::yield_now() => {
                        self.process_deferred_retries();
                        self.command_burst = 0;
                        self.assert_bounds();
                        continue;
                    }
                }
            } else {
                tokio::select! {
                    () = self.source_cancel.cancelled() => break,
                    () = runtime_cancel.cancelled() => break,
                    command = self.command_rx.recv() => {
                        let Some(command) = command else { break; };
                        command
                    }
                    retry = wait_for_retry(&mut self.retry_wait) => {
                        self.handle_retry_deadline(retry);
                        self.command_burst = 0;
                        self.assert_bounds();
                        continue;
                    }
                }
            };
            self.command_burst = self.command_burst.saturating_add(1);
            match command {
                WorkerCommand::Demand(update) => self.handle_demand(update),
                WorkerCommand::Refresh(settler) => self.handle_refresh(settler),
                WorkerCommand::Retry(request, settler) => self.handle_retry(request, settler),
                WorkerCommand::BatchFinished(completion) => {
                    self.enqueue_batch_completion(completion);
                }
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                WorkerCommand::InstallPreparedCompletionGate {
                    entered,
                    release,
                    completed,
                    installed,
                } => {
                    // Dropping an untriggered handle closes its release sender
                    // outside the worker. Prune that dead gate before deciding
                    // whether this replacement can install.
                    if self.prepared_completion_gate.as_mut().is_some_and(|gate| {
                        matches!(
                            gate.release.try_recv(),
                            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
                        )
                    }) {
                        self.prepared_completion_gate = None;
                    }
                    let available = self.prepared_completion_gate.is_none();
                    if available {
                        self.prepared_completion_gate = Some(PreparedCompletionGate {
                            triggered: false,
                            entered,
                            release,
                            completed: Some(completed),
                        });
                    }
                    let _ = installed.send(available);
                }
                #[cfg(feature = "test-introspection")]
                WorkerCommand::BlockForTest { entered, release } => {
                    let _ = entered.send(());
                    tokio::select! {
                        () = self.source_cancel.cancelled() => break,
                        () = runtime_cancel.cancelled() => break,
                        _ = release => {}
                    }
                }
                #[cfg(feature = "test-introspection")]
                WorkerCommand::InstallActiveMutationBarrierForTest {
                    after_steps,
                    entered,
                    release,
                    armed,
                } => {
                    self.active_mutation_barrier = Some(ActiveMutationBarrier {
                        remaining: after_steps,
                        triggered: after_steps == 0,
                        entered,
                        release,
                    });
                    let _ = armed.send(());
                }
                #[cfg(feature = "test-introspection")]
                WorkerCommand::SetNextAttemptForTest { next, done } => {
                    self.next_attempt = next;
                    let _ = done.send(());
                }
                #[cfg(feature = "test-introspection")]
                WorkerCommand::InspectForTest { respond } => {
                    let _ = respond.send(self.metadata_for_test());
                }
            }
            self.assert_bounds();
        }
        for batch in self.active_batches.values() {
            batch.cancellation.cancel();
        }
        self.retry_wait = None;
        self.diagnostics.in_flight.store(0, Ordering::Relaxed);
        Ok(())
    }

    #[cfg(feature = "test-introspection")]
    fn metadata_for_test(&self) -> super::TiledWorkerMetadataForTest {
        super::TiledWorkerMetadataForTest {
            live_leases: self.live_leases.len(),
            desired_tiles: self.desired.len(),
            stale_origin_pins: self.stale_origin_pins.len(),
            latest_attempts: self.metadata.latest_attempts.size(),
            active_batches: self
                .active_batches
                .len()
                .saturating_add(self.batch_starts.len())
                .saturating_add(self.admission_start_slots),
            active_batch_members: self
                .active_batches
                .values()
                .map(|batch| batch.requests.len())
                .chain(self.batch_starts.iter().map(|start| start.batch_len))
                .chain(
                    self.admissions
                        .iter()
                        .filter(|admission| matches!(&admission.target, AdmissionTarget::Start(_)))
                        .map(AdmissionCursor::member_count),
                )
                .sum(),
            queued_batches: self.queued.len().saturating_add(self.admission_queue_slots),
            queued_tiles: self
                .queued
                .iter()
                .map(|batch| batch.planned.len())
                .chain(
                    self.admissions
                        .iter()
                        .filter(|admission| matches!(&admission.target, AdmissionTarget::Queue))
                        .map(AdmissionCursor::member_count),
                )
                .sum(),
            retry_counts: self.metadata.retry_counts.size(),
            scheduled_retries: self.metadata.scheduled_retries.size(),
            scheduled_retry_deadlines: self.metadata.retry_deadlines.size(),
            live_retry_waits: usize::from(self.retry_wait.is_some()),
            manual_retry_keys: self.metadata.manual_retry_keys.size(),
            failed_keys: self.metadata.failed_keys.size(),
        }
    }

    /// Audits all cross-collection resource formulas together in debug/test
    /// builds so a local mutation cannot hide a global bound violation.
    #[allow(clippy::too_many_lines)]
    fn assert_bounds(&self) {
        let active_member_limit = self
            .config
            .max_in_flight
            .checked_mul(self.config.max_batch_tiles)
            .expect("validated active member bound");
        let queued_tile_limit = self
            .config
            .max_queued
            .checked_mul(self.config.max_batch_tiles)
            .expect("validated queued tile bound");
        debug_assert!(self.live_leases.len() <= self.config.max_queued);
        debug_assert!(self.manual_retries.len() <= self.config.max_queued);
        debug_assert!(
            self.desired.len()
                <= self
                    .config
                    .max_desired_tiles()
                    .expect("validated desired bound")
        );
        debug_assert!(self.stale_origin_pins.len() <= self.desired.len());
        debug_assert!(
            self.active_batches
                .len()
                .checked_add(self.batch_starts.len())
                .and_then(|count| count.checked_add(self.admission_start_slots))
                .is_some_and(|count| count <= self.config.max_in_flight)
        );
        debug_assert_eq!(
            self.admission_start_slots,
            self.admissions
                .iter()
                .filter(|admission| matches!(&admission.target, AdmissionTarget::Start(_)))
                .count()
        );
        debug_assert_eq!(
            self.admission_queue_slots,
            self.admissions
                .iter()
                .filter(|admission| matches!(&admission.target, AdmissionTarget::Queue))
                .count()
        );
        debug_assert!(
            self.batch_starts
                .iter()
                .map(|start| start.batch_len)
                .chain(
                    self.admissions
                        .iter()
                        .filter(|admission| {
                            matches!(&admission.target, AdmissionTarget::Start(_))
                        })
                        .map(AdmissionCursor::member_count)
                )
                .sum::<usize>()
                <= active_member_limit
        );
        debug_assert!(
            self.active_batches
                .values()
                .map(|batch| batch.requests.len())
                .sum::<usize>()
                <= active_member_limit
        );
        debug_assert!(self.metadata.latest_attempts.size() <= active_member_limit);
        debug_assert!(
            self.queued
                .len()
                .checked_add(self.admission_queue_slots)
                .is_some_and(|count| count <= self.config.max_queued)
        );
        debug_assert!(
            self.queued
                .iter()
                .map(|batch| batch.planned.len())
                .chain(
                    self.admissions
                        .iter()
                        .filter(|admission| { matches!(&admission.target, AdmissionTarget::Queue) })
                        .map(AdmissionCursor::member_count)
                )
                .sum::<usize>()
                <= queued_tile_limit
        );
        let pruning_previous = self
            .planning_commit
            .as_ref()
            .filter(|commit| commit.phase == PlanningCommitPhase::PruneMetadata)
            .map(|commit| commit.previous.as_ref());
        let metadata_authorization_limit =
            pruning_previous.map_or(self.desired.len(), |previous| {
                self.desired
                    .len()
                    .checked_add(previous.len())
                    .expect("validated desired authorization union bound")
            });
        let metadata_key_is_authorized = |key: &TileCacheKey<ColumnKey>| {
            self.desired.contains_key(key)
                || pruning_previous.is_some_and(|previous| previous.contains_key(key))
        };
        debug_assert!(self.metadata.retry_counts.size() <= metadata_authorization_limit);
        debug_assert!(self.metadata.scheduled_retries.size() <= metadata_authorization_limit);
        debug_assert!(
            self.metadata
                .retry_counts
                .iter()
                .all(|(key, _)| metadata_key_is_authorized(key))
        );
        debug_assert!(
            self.metadata
                .scheduled_retries
                .iter()
                .all(|(key, _)| metadata_key_is_authorized(key))
        );
        debug_assert!(
            self.metadata.deferred_retries.size() <= self.metadata.scheduled_retries.size()
        );
        debug_assert_eq!(
            self.metadata.scheduled_retries.size(),
            self.metadata.retry_deadlines.size() + self.metadata.deferred_retries.size()
        );
        debug_assert!(self.metadata.scheduled_retries.iter().all(|(key, retry)| {
            let deadline = self
                .metadata
                .retry_deadlines
                .get(&(retry.deadline, retry.failed_attempt))
                .is_some_and(|scheduled| scheduled == key);
            let deferred = self.metadata.deferred_retries.contains_key(key);
            deadline != deferred
        }));
        debug_assert_eq!(
            self.retry_wait.is_some(),
            self.retry_wait_identity.is_some()
        );
        debug_assert_eq!(
            self.retry_wait_identity,
            self.metadata
                .retry_deadlines
                .first()
                .map(|(identity, _)| *identity)
        );
        debug_assert!(
            self.metadata
                .deferred_retries
                .iter()
                .all(|(key, (_, failed_attempt))| {
                    self.metadata
                        .scheduled_retries
                        .get(key)
                        .is_some_and(|retry| retry.failed_attempt == *failed_attempt)
                })
        );
        debug_assert!(self.metadata.manual_retry_keys.size() <= metadata_authorization_limit);
        debug_assert!(self.metadata.failed_keys.size() <= metadata_authorization_limit);
        debug_assert!(
            self.metadata
                .manual_retry_keys
                .iter()
                .all(|(key, _)| metadata_key_is_authorized(key))
        );
        debug_assert!(
            self.metadata
                .failed_keys
                .iter()
                .all(|(key, _)| metadata_key_is_authorized(key))
        );
        if let Some(planning) = &self.planning {
            let desired_limit = self
                .config
                .max_desired_tiles()
                .expect("validated desired bound");
            debug_assert!(planning.planned.next.len() <= desired_limit);
            debug_assert!(planning.visible_scratch.len() <= self.config.max_tiles);
            debug_assert!(planning.rejected_leases.len() <= self.live_leases.len());
            debug_assert!(
                planning.planned.rejected_regions.len() <= self.live_leases.len().saturating_mul(3)
            );
        }
        debug_assert!(self.queued_keys.len() <= queued_tile_limit);
    }

    fn handle_demand(&mut self, update: DemandUpdate<ColumnKey>) {
        let previous = self.live_leases.get(&update.lease_id);
        let next = (!update.released)
            .then_some(update.demand.as_ref())
            .flatten()
            .filter(|demand| demand.data_generation() == self.data_generation);
        let policy_changed = match (previous, next) {
            (Some(previous), Some(next)) => !previous.same_policy_identity(next),
            (None, None) => false,
            (Some(_), None) | (None, Some(_)) => true,
        };
        if policy_changed {
            self.note_policy_change();
        }
        if update.released {
            self.live_leases.remove(&update.lease_id);
        } else if let Some(demand) = update.demand {
            if demand.data_generation() == self.data_generation {
                self.live_leases.insert(update.lease_id, demand);
            } else {
                self.live_leases.remove(&update.lease_id);
            }
        } else {
            self.live_leases.remove(&update.lease_id);
        }
        if self.publication_exhausted {
            return;
        }
        if policy_changed {
            self.restart_planning();
        }
    }

    fn handle_refresh(&mut self, settler: IntentSettler) {
        self.note_policy_change();
        if self.publication_exhausted {
            settler.settle(IntentState::Rejected {
                error: TableDataError::invalid("tiled source publication is exhausted"),
            });
            return;
        }
        let generation_exhausted = || IntentState::Rejected {
            error: TableDataError::invalid("tiled source data generation is exhausted"),
        };
        let Some(data_generation) = self.data_generation.checked_add(1) else {
            if let Some((sequence, revisions)) = self.next_content_transition() {
                self.enter_terminal(
                    TableDataError::invalid("tiled source data generation is exhausted"),
                    sequence,
                    revisions,
                );
            }
            settler.settle(generation_exhausted());
            return;
        };
        if data_generation == u64::MAX {
            if let Some((sequence, revisions)) = self.next_content_transition() {
                self.enter_terminal(
                    TableDataError::invalid("tiled source data generation is exhausted"),
                    sequence,
                    revisions,
                );
            }
            settler.settle(generation_exhausted());
            return;
        }
        let Some((sequence, revisions)) = self.next_content_transition() else {
            settler.settle(IntentState::Rejected {
                error: TableDataError::invalid("tiled source cannot publish another change"),
            });
            return;
        };
        self.data_generation = data_generation;
        self.planning = None;
        self.planning_commit = None;
        self.live_leases.clear();
        self.desired = Arc::new(FxHashMap::default());
        self.desired_order = Arc::new(Vec::new());
        self.desired_policy_revision = Arc::clone(&self.policy_revision);
        self.stale_origin_pins = Arc::new(FxHashMap::default());
        self.metadata = Arc::new(MetadataRoots::new());
        for batch in self.active_batches.values() {
            batch.cancellation.cancel();
        }
        self.active_batches.clear();
        self.retry_wait = None;
        self.retry_wait_identity = None;
        self.deferred_retry_waiting_for_capacity = false;
        self.retire_queued_work();
        self.diagnostics.desired_tiles.store(0, Ordering::Relaxed);
        self.diagnostics.pinned_tiles.store(0, Ordering::Relaxed);
        let refreshed = self
            .snapshot
            .load_full()
            .with_stale_generation(data_generation, revisions);
        self.snapshot.store(refreshed);
        self.revisions = revisions;
        self.change_sequence = sequence;
        self.changes
            .publish_unlocked(TableChangeSet::Data(DataChangeSet {
                sequence,
                revisions,
                kind: DataChangeKind::Reset,
            }));
        settler.settle(IntentState::Committed);
    }

    fn handle_retry(&mut self, admitted: AdmittedRetry<ColumnKey>, settler: IntentSettler) {
        if self.publication_exhausted {
            settler.settle(IntentState::Rejected {
                error: TableDataError::invalid("tiled source publication is exhausted"),
            });
            return;
        }
        if admitted.request.data_generation != self.data_generation {
            settler.settle(IntentState::Rejected {
                error: TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "retry targets a stale tiled data generation",
                ),
            });
            return;
        }
        self.manual_retries.push_back(ManualRetryCursor::new(
            admitted,
            Arc::clone(&self.desired),
            Arc::clone(&self.desired_order),
            Arc::clone(&self.desired_policy_revision),
            Arc::clone(&self.policy_revision),
            !Arc::ptr_eq(&self.desired_policy_revision, &self.policy_revision),
        ));
        settler.settle(IntentState::Committed);
    }

    fn retain_manual_retry_request(
        &mut self,
        retry: &mut ManualRetryCursor<ColumnKey>,
        planned: PlannedRequest<ColumnKey>,
    ) {
        if retry.batch.is_empty()
            || can_append_request(&retry.batch, &planned, self.config.max_batch_tiles)
        {
            if retry.batch.try_reserve(1).is_err() {
                if let Some((sequence, revisions)) = self.next_content_transition() {
                    self.enter_terminal(
                        TableDataError::new(
                            TableErrorKind::BudgetExceeded,
                            "manual retry batch scratch allocation failed",
                        ),
                        sequence,
                        revisions,
                    );
                }
                retry.phase = ManualRetryPhase::Complete;
                return;
            }
            retry.batch.push(planned);
        } else {
            retry.pending = Some(planned);
            retry.phase = ManualRetryPhase::SubmitBatch;
        }
    }

    /// Advances exactly one phase of selector normalization, desired scanning,
    /// admission, or exact-owner cleanup for one manual retry intent.
    #[allow(clippy::too_many_lines)]
    fn advance_one_manual_retry_step(&mut self) {
        let Some(mut retry) = self.manual_retries.pop_front() else {
            return;
        };
        if retry.phase == ManualRetryPhase::WaitForPlanning {
            if self.publication_exhausted
                || retry.data_generation != self.data_generation
                || !Arc::ptr_eq(&self.policy_revision, &retry.target_policy_revision)
            {
                retry.phase = ManualRetryPhase::CancelCleanup;
            } else if Arc::ptr_eq(&self.desired_policy_revision, &retry.target_policy_revision) {
                retry.desired = Arc::clone(&self.desired);
                retry.desired_order = Arc::clone(&self.desired_order);
                retry.policy_revision = Arc::clone(&retry.target_policy_revision);
                retry.phase = ManualRetryPhase::BuildRows;
            } else {
                self.manual_retries.push_front(retry);
                return;
            }
        }
        if (self.publication_exhausted
            || retry.data_generation != self.data_generation
            || !Arc::ptr_eq(&self.policy_revision, &retry.policy_revision))
            && retry.phase != ManualRetryPhase::CancelCleanup
        {
            retry.phase = ManualRetryPhase::CancelCleanup;
        }
        match retry.phase {
            ManualRetryPhase::WaitForPlanning => {
                unreachable!("waiting retry either remains queued or binds installed roots")
            }
            ManualRetryPhase::BuildRows => {
                if let Some(range) = retry.rows_input.next() {
                    let start = range.start().get();
                    let end = range.end_exclusive().get();
                    retry
                        .row_intervals
                        .entry(start)
                        .and_modify(|existing| *existing = (*existing).max(end))
                        .or_insert(end);
                } else {
                    retry.phase = ManualRetryPhase::MergeRows;
                }
            }
            ManualRetryPhase::MergeRows => {
                if let Some((start, end)) = retry.row_intervals.pop_first() {
                    if let Some((current_start, current_end)) = retry.current_row {
                        if start <= current_end {
                            retry.current_row = Some((current_start, current_end.max(end)));
                        } else {
                            retry.rows.push(
                                AxisRange::from_u64(current_start, current_end)
                                    .expect("retry row ranges remain non-empty"),
                            );
                            retry.current_row = Some((start, end));
                        }
                    } else {
                        retry.current_row = Some((start, end));
                    }
                } else if let Some((start, end)) = retry.current_row.take() {
                    retry.rows.push(
                        AxisRange::from_u64(start, end).expect("retry row ranges remain non-empty"),
                    );
                } else {
                    retry.phase = ManualRetryPhase::BuildColumns;
                }
            }
            ManualRetryPhase::BuildColumns => match &mut retry.columns {
                ManualRetryColumns::All => retry.phase = ManualRetryPhase::ScanDesired,
                ManualRetryColumns::Keys { input, indexed } => {
                    if let Some(key) = input.next() {
                        indexed.insert(key);
                    } else {
                        retry.phase = ManualRetryPhase::ScanDesired;
                    }
                }
            },
            ManualRetryPhase::ScanDesired => {
                if let Some(planned) = retry.current_planned.as_ref() {
                    if let Some((_, column)) = planned.key.columns.get(retry.current_column) {
                        retry.current_column += 1;
                        if retry.indexed_column_matches(column) {
                            let planned = retry
                                .current_planned
                                .take()
                                .expect("matching projected retry request remains selected");
                            self.retain_manual_retry_request(&mut retry, planned);
                        }
                    } else {
                        retry.current_planned = None;
                    }
                } else {
                    let Some(key) = retry.desired_order.get(retry.cursor) else {
                        retry.phase = ManualRetryPhase::DrainColumnIndex;
                        self.manual_retries.push_front(retry);
                        return;
                    };
                    retry.cursor += 1;
                    let planned = retry
                        .desired
                        .get(key)
                        .expect("retry desired order points at a request")
                        .clone();
                    if retry.row_matches(planned.rows) {
                        if retry.columns_are_all() {
                            self.retain_manual_retry_request(&mut retry, planned);
                        } else {
                            retry.current_planned = Some(planned);
                            retry.current_column = 0;
                        }
                    }
                }
            }
            ManualRetryPhase::DrainColumnIndex => {
                if !retry.drain_one_column_key() {
                    retry.scan_complete = true;
                    if retry.batch.is_empty() {
                        retry.phase = ManualRetryPhase::Complete;
                    } else {
                        retry.phase = ManualRetryPhase::SubmitBatch;
                    }
                }
            }
            ManualRetryPhase::SubmitBatch => {
                let batch = std::mem::take(&mut retry.batch);
                match self.start_or_queue(batch, Some(Arc::clone(&retry.manual_retry_owner)), None)
                {
                    Ok(()) => {
                        if let Some(pending) = retry.pending.take() {
                            self.retain_manual_retry_request(&mut retry, pending);
                        }
                        if retry.phase != ManualRetryPhase::Complete {
                            retry.phase = if retry.scan_complete {
                                if retry.batch.is_empty() {
                                    ManualRetryPhase::Complete
                                } else {
                                    ManualRetryPhase::SubmitBatch
                                }
                            } else {
                                ManualRetryPhase::ScanDesired
                            };
                        }
                    }
                    Err(batch) => {
                        retry.rejected_cleanup = Some(batch.into_iter());
                        retry.phase = ManualRetryPhase::CleanupRejected;
                    }
                }
            }
            ManualRetryPhase::CleanupRejected => {
                let cleanup = retry
                    .rejected_cleanup
                    .as_mut()
                    .expect("rejected retry batch retains incremental cleanup");
                if cleanup.next().is_none() {
                    retry.rejected_cleanup = None;
                    if let Some(pending) = retry.pending.take() {
                        self.retain_manual_retry_request(&mut retry, pending);
                    }
                    if retry.phase != ManualRetryPhase::Complete {
                        retry.phase = if retry.scan_complete {
                            if retry.batch.is_empty() {
                                ManualRetryPhase::Complete
                            } else {
                                ManualRetryPhase::SubmitBatch
                            }
                        } else {
                            ManualRetryPhase::ScanDesired
                        };
                    }
                }
            }
            ManualRetryPhase::CancelCleanup => {
                let planned = retry
                    .rejected_cleanup
                    .as_mut()
                    .and_then(|cleanup| cleanup.next())
                    .or_else(|| retry.pending.take())
                    .or_else(|| retry.current_planned.take())
                    .or_else(|| retry.batch.pop());
                if planned.is_none()
                    && (retry.rows_input.next().is_some()
                        || retry.row_intervals.pop_first().is_some())
                {
                } else if planned.is_none() {
                    let drained_column_input = match &mut retry.columns {
                        ManualRetryColumns::All => false,
                        ManualRetryColumns::Keys { input, .. } => input.next().is_some(),
                    };
                    if !drained_column_input && !retry.drain_one_column_key() {
                        retry.rejected_cleanup = None;
                        retry.phase = ManualRetryPhase::Complete;
                    }
                }
            }
            ManualRetryPhase::Complete => {}
        }
        if retry.phase != ManualRetryPhase::Complete {
            self.manual_retries.push_front(retry);
        }
    }

    fn handle_automatic_retry(
        &mut self,
        request: PlannedRequest<ColumnKey>,
        failed_attempt: u64,
    ) -> bool {
        let scheduled_is_current = self
            .metadata
            .scheduled_retries
            .get(&request.key)
            .is_some_and(|retry| retry.failed_attempt == failed_attempt);
        if !scheduled_is_current {
            return false;
        }
        if self.metadata.latest_attempts.contains_key(&request.key) {
            self.remove_scheduled_retry(&request.key);
            return false;
        }
        if self.metadata.manual_retry_keys.contains_key(&request.key) {
            // The exact manual owner is authoritative for this key. Preserve
            // the automatic schedule until that owner either starts or is
            // incrementally retired, then wake deferred processing.
            return true;
        }
        let Some(current) = self.desired.get(&request.key).cloned() else {
            self.remove_scheduled_retry(&request.key);
            return false;
        };
        if self
            .start_or_queue(
                vec![current.clone()],
                None,
                Some((current.key.clone(), failed_attempt)),
            )
            .is_err()
        {
            return true;
        }
        // Admission consumes the schedule only in the same worker step that
        // transfers the request to an authoritative start/queue slot.
        true
    }

    fn handle_retry_deadline(&mut self, identity: (Instant, u64)) {
        self.retry_wait = None;
        self.retry_wait_identity = None;
        let Some(key) = self.metadata.retry_deadlines.get(&identity).cloned() else {
            self.rearm_retry_wait();
            return;
        };
        let current = self
            .metadata
            .scheduled_retries
            .get(&key)
            .is_some_and(|retry| {
                retry.failed_attempt == identity.1 && retry.deadline == identity.0
            });
        let deferred = current.then(|| self.desired.get(&key).cloned()).flatten();
        self.mutate_metadata(|metadata| {
            metadata.retry_deadlines.remove_mut(&identity);
            if current {
                if let Some(request) = deferred {
                    metadata
                        .deferred_retries
                        .insert_mut(key.clone(), (request, identity.1));
                } else {
                    metadata.scheduled_retries.remove_mut(&key);
                    metadata.deferred_retries.remove_mut(&key);
                }
            }
        });
        self.deferred_retry_waiting_for_capacity = false;
        self.rearm_retry_wait();
    }

    fn remove_scheduled_retry(&mut self, key: &TileCacheKey<ColumnKey>) -> bool {
        let removed = self.mutate_metadata(|metadata| remove_scheduled_retry_roots(metadata, key));
        if removed {
            self.rearm_retry_wait();
        }
        if self.metadata.deferred_retries.size() == 0 {
            self.deferred_retry_waiting_for_capacity = false;
        }
        removed
    }

    fn rearm_retry_wait(&mut self) {
        let next = self.metadata.retry_deadlines.first().map(|(key, _)| *key);
        if next == self.retry_wait_identity {
            return;
        }
        self.retry_wait = None;
        self.retry_wait_identity = next;
        let Some(identity) = next else {
            return;
        };
        let delay = self.clock.delay_until(identity.0);
        self.retry_wait = Some(Box::pin(async move {
            delay.await;
            identity
        }));
    }

    fn process_deferred_retries(&mut self) {
        if self.deferred_retry_waiting_for_capacity {
            return;
        }
        let Some((request, failed_attempt)) = self
            .metadata
            .deferred_retries
            .iter()
            .next()
            .map(|(_, (request, failed_attempt))| (request.clone(), *failed_attempt))
        else {
            return;
        };
        self.deferred_retry_waiting_for_capacity =
            self.handle_automatic_retry(request, failed_attempt);
    }

    fn has_processable_deferred_retry(&self) -> bool {
        !self.deferred_retry_waiting_for_capacity && self.metadata.deferred_retries.size() != 0
    }

    fn enqueue_batch_completion(
        &mut self,
        completion: BatchCompletion<CellInput, RowKey, ColumnKey>,
    ) {
        let preserve_preemption_cleanup = self.planning_commit.as_ref().is_some_and(|commit| {
            commit.phase == PlanningCommitPhase::CancelBatches
                && commit
                    .cancel_batch
                    .as_ref()
                    .is_some_and(|batch| batch.removing_attempts)
        });
        if !preserve_preemption_cleanup && self.planning_commit.take().is_some() {
            self.planning = Some(PlanningSession::new());
        }
        self.pending_completions.push_back(completion);
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn trigger_prepared_completion_gate(&mut self) -> bool {
        let should_trigger = self.completion.as_ref().is_some_and(|completion| {
            matches!(completion.phase, CompletionPhase::PrepareValidation)
                && !completion.passed_prepared_completion_gate
        });
        if !should_trigger {
            return false;
        }
        let Some(gate) = self.prepared_completion_gate.as_mut() else {
            return false;
        };
        if gate.triggered {
            return false;
        }
        gate.triggered = true;
        let completion = self
            .completion
            .as_mut()
            .expect("prepared completion work exists");
        completion.passed_prepared_completion_gate = true;
        completion.prepared_completion_completed = gate.completed.take();
        true
    }

    #[cfg(feature = "bench-internals")]
    fn trigger_tile_completion_gate(&mut self) -> bool {
        let at_validation = self.completion.as_ref().is_some_and(|completion| {
            matches!(completion.phase, CompletionPhase::PrepareValidation)
                && !completion.passed_prepared_completion_gate
        });
        if !at_validation {
            return false;
        }
        let Some(signal) = self.tile_completion_gate.trigger() else {
            return false;
        };
        let completion = self
            .completion
            .as_mut()
            .expect("gated completion work exists");
        completion.passed_prepared_completion_gate = true;
        completion.tile_completion_signal = Some(signal);
        true
    }

    fn advance_worker_turn(&mut self) {
        if !self.pending_completions.is_empty()
            && self.planning_commit.as_ref().is_some_and(|commit| {
                commit.phase == PlanningCommitPhase::CancelBatches
                    && commit
                        .cancel_batch
                        .as_ref()
                        .is_some_and(|batch| batch.removing_attempts)
            })
        {
            self.advance_planning_turn();
            return;
        }
        if self.completion_waits_for_planning()
            && (self.planning.is_some() || self.planning_commit.is_some())
        {
            // The retained validated response keeps its exact attempt markers
            // live while the replacement plan installs. Planning therefore
            // cannot schedule duplicate I/O for those keys, and the
            // completion can subsequently rebase against authoritative roots.
            self.advance_planning_turn();
            return;
        }
        if self.completion.is_some() || !self.pending_completions.is_empty() {
            for _ in 0..self.config.max_work_units_per_turn {
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                if self.trigger_prepared_completion_gate() {
                    return;
                }
                #[cfg(feature = "bench-internals")]
                if self.trigger_tile_completion_gate() {
                    return;
                }
                self.diagnostics
                    .completion_steps
                    .fetch_add(1, Ordering::Relaxed);
                self.advance_completion_turn();
                if self.completion.is_none() && self.pending_completions.is_empty() {
                    return;
                }
            }
            self.diagnostics
                .completion_yields
                .fetch_add(1, Ordering::Relaxed);
        } else if !self.retired_queues.is_empty() {
            for _ in 0..self.config.max_work_units_per_turn {
                self.diagnostics
                    .retired_queue_steps
                    .fetch_add(1, Ordering::Relaxed);
                self.advance_one_retired_queue_step();
                if self.retired_queues.is_empty() {
                    return;
                }
            }
        } else if !self.admissions.is_empty() {
            for _ in 0..self.config.max_work_units_per_turn {
                self.diagnostics
                    .admission_steps
                    .fetch_add(1, Ordering::Relaxed);
                self.advance_one_admission_step();
                if self.admissions.is_empty() {
                    return;
                }
            }
        } else if !self.manual_retries.is_empty() {
            if self.manual_retries.front().is_some_and(|retry| {
                retry.phase == ManualRetryPhase::WaitForPlanning
                    && Arc::ptr_eq(&self.policy_revision, &retry.target_policy_revision)
                    && (self.planning.is_some() || self.planning_commit.is_some())
            }) {
                self.advance_planning_turn();
                return;
            }
            for _ in 0..self.config.max_work_units_per_turn {
                self.diagnostics
                    .manual_retry_steps
                    .fetch_add(1, Ordering::Relaxed);
                self.advance_one_manual_retry_step();
                if self.manual_retries.is_empty() {
                    return;
                }
            }
        } else if !self.batch_starts.is_empty() {
            for _ in 0..self.config.max_work_units_per_turn {
                self.diagnostics
                    .batch_start_steps
                    .fetch_add(1, Ordering::Relaxed);
                self.advance_one_batch_start_step();
                if self.batch_starts.is_empty() {
                    return;
                }
            }
        } else {
            self.advance_planning_turn();
        }
    }

    fn completion_waits_for_planning(&self) -> bool {
        self.completion.as_ref().is_some_and(|completion| {
            (matches!(completion.phase, CompletionPhase::ApplyValidated)
                && completion
                    .apply
                    .as_ref()
                    .is_some_and(|apply| apply.phase == CompletionApplyPhase::WaitingForPlanning))
                || (matches!(completion.phase, CompletionPhase::ApplyError)
                    && completion
                        .error_apply
                        .as_ref()
                        .is_some_and(|apply| apply.phase == ErrorApplyPhase::WaitingForPlanning))
        })
    }

    /// Keeps completion validation, publication, cleanup, and queue promotion
    /// in one explicit atomic state machine while charging bounded turn fuel.
    #[allow(clippy::too_many_lines)]
    fn advance_completion_turn(&mut self) {
        if self.completion.is_none() {
            let Some(completion) = self.pending_completions.pop_front() else {
                return;
            };
            let BatchCompletion {
                requests,
                result,
                permit,
                policy_revision,
                manual_retry_owner,
            } = completion;
            self.completion = Some(CompletionWork {
                requests,
                result: Some(result),
                permit: Some(permit),
                cursor: 0,
                current_requests: Vec::new(),
                current_original_positions: Vec::new(),
                validation: None,
                policy_revision,
                apply: None,
                error_apply: None,
                manual_retry_owner,
                draining_queued_batch: None,
                phase: CompletionPhase::Account,
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                passed_prepared_completion_gate: false,
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                prepared_completion_completed: None,
                #[cfg(feature = "bench-internals")]
                tile_completion_signal: None,
            });
        }
        let mut completion = self.completion.take().expect("completion work exists");
        match completion.phase {
            CompletionPhase::Account => {
                let batch_id = completion
                    .requests
                    .first()
                    .map_or(0, |request| request.attempt_generation);
                self.active_batches.remove(&batch_id);
                completion.phase = CompletionPhase::FilterCurrent;
            }
            CompletionPhase::FilterCurrent => {
                let Some(request) = completion.requests.get(completion.cursor) else {
                    completion.phase = CompletionPhase::PrepareValidation;
                    return self.completion = Some(completion);
                };
                let original_position = completion.cursor;
                completion.cursor += 1;
                if request.key.data_generation == self.data_generation
                    && (self.desired.contains_key(&request.key)
                        || request.priority == DemandPriority::Visible)
                    && self.metadata.latest_attempts.get(&request.key).copied()
                        == Some(request.attempt_generation)
                {
                    completion
                        .current_original_positions
                        .push(original_position);
                    completion.current_requests.push(request.clone());
                }
            }
            CompletionPhase::PrepareValidation => {
                let result = completion
                    .result
                    .take()
                    .expect("completion result is processed once");
                match result {
                    Ok(loaded) => {
                        completion.validation = Some(LoadedBatchValidationCursor::new(
                            Arc::clone(&completion.requests),
                            std::mem::take(&mut completion.current_requests),
                            std::mem::take(&mut completion.current_original_positions),
                            loaded,
                            self.canonical_rows.clone(),
                        ));
                        completion.phase = CompletionPhase::ValidateLoaded;
                    }
                    Err(error) => {
                        completion.error_apply = self.begin_error_apply(
                            std::mem::take(&mut completion.current_requests),
                            error,
                            Arc::clone(&completion.policy_revision),
                        );
                        completion.phase = if completion.error_apply.is_some() {
                            CompletionPhase::ApplyError
                        } else {
                            completion.cursor = 0;
                            CompletionPhase::CleanupAttempts
                        };
                    }
                }
            }
            CompletionPhase::ValidateLoaded => {
                match completion
                    .validation
                    .as_mut()
                    .expect("loaded completion validation cursor exists")
                    .advance()
                {
                    LoadedBatchValidationProgress::Pending { projection_visit } => {
                        if projection_visit {
                            self.diagnostics
                                .completion_validation_visits
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    LoadedBatchValidationProgress::Complete(Ok(validated)) => {
                        completion.validation = None;
                        completion.apply = self.begin_completion_apply(
                            validated,
                            Arc::clone(&completion.policy_revision),
                        );
                        completion.phase = if completion.apply.is_some() {
                            CompletionPhase::ApplyValidated
                        } else {
                            completion.cursor = 0;
                            CompletionPhase::CleanupAttempts
                        };
                    }
                    LoadedBatchValidationProgress::Complete(Err(error)) => {
                        let current = completion
                            .validation
                            .as_ref()
                            .expect("failed validation cursor remains available")
                            .current_requests()
                            .to_vec();
                        completion.validation = None;
                        completion.error_apply = self.begin_error_apply(
                            current,
                            error,
                            Arc::clone(&completion.policy_revision),
                        );
                        completion.phase = if completion.error_apply.is_some() {
                            CompletionPhase::ApplyError
                        } else {
                            completion.cursor = 0;
                            CompletionPhase::CleanupAttempts
                        };
                    }
                }
            }
            CompletionPhase::ApplyValidated => {
                let mut apply = completion
                    .apply
                    .take()
                    .expect("validated completion apply state exists");
                if self.advance_completion_apply(&mut apply) {
                    completion.cursor = 0;
                    completion.phase = CompletionPhase::CleanupAttempts;
                } else {
                    completion.apply = Some(apply);
                }
            }
            CompletionPhase::ApplyError => {
                let mut apply = completion
                    .error_apply
                    .take()
                    .expect("completion error apply state exists");
                if self.advance_error_apply(&mut apply) {
                    completion.cursor = 0;
                    completion.phase = CompletionPhase::CleanupAttempts;
                } else {
                    completion.error_apply = Some(apply);
                }
            }
            CompletionPhase::CleanupAttempts => {
                let Some(request) = completion.requests.get(completion.cursor) else {
                    completion.phase = CompletionPhase::Release;
                    self.completion = Some(completion);
                    return;
                };
                completion.cursor += 1;
                if self.metadata.latest_attempts.get(&request.key).copied()
                    == Some(request.attempt_generation)
                {
                    let manual_retry_owner = completion.manual_retry_owner.as_ref().map(Arc::clone);
                    self.mutate_metadata(|metadata| {
                        metadata.latest_attempts.remove_mut(&request.key);
                        if let Some(owner) = manual_retry_owner.as_ref() {
                            remove_manual_retry_owner(metadata, &request.key, owner);
                        }
                    });
                }
            }
            CompletionPhase::Release => {
                self.diagnostics.in_flight.fetch_sub(1, Ordering::Relaxed);
                drop(completion.permit.take());
                self.deferred_retry_waiting_for_capacity = false;
                completion.phase = CompletionPhase::DrainQueued;
            }
            CompletionPhase::DrainQueued => {
                let Some(batch) = self.queued.pop_front() else {
                    completion.phase = CompletionPhase::Complete;
                    self.completion = Some(completion);
                    return;
                };
                completion.draining_queued_batch = Some(batch);
                completion.cursor = 0;
                completion.phase = CompletionPhase::DrainQueuedKeys;
            }
            CompletionPhase::DrainQueuedKeys => {
                self.diagnostics
                    .queued_drain_steps
                    .fetch_add(1, Ordering::Relaxed);
                let batch = completion
                    .draining_queued_batch
                    .as_ref()
                    .expect("queued completion drain retains its selected batch");
                if let Some(request) = batch.planned.get(completion.cursor) {
                    completion.cursor += 1;
                    self.queued_keys.remove(&request.key);
                } else {
                    let batch = completion
                        .draining_queued_batch
                        .as_ref()
                        .expect("drained queued batch remains available");
                    if !Arc::ptr_eq(&self.policy_revision, &batch.policy_revision) {
                        completion.phase = CompletionPhase::CleanupStaleQueuedBatch;
                        self.completion = Some(completion);
                        return;
                    }
                    let batch = completion
                        .draining_queued_batch
                        .take()
                        .expect("current-policy drained queued batch moves into admission");
                    let manual_retry_owner = batch.manual_retry_owner.as_ref().map(Arc::clone);
                    let automatic_retry = batch.automatic_retry.clone();
                    let readmitted = self
                        .start_or_queue(batch.planned, manual_retry_owner, automatic_retry)
                        .is_ok();
                    debug_assert!(
                        readmitted,
                        "popping one queue slot and releasing one permit always readmits its batch"
                    );
                    completion.phase = CompletionPhase::Complete;
                }
            }
            CompletionPhase::CleanupStaleQueuedBatch => {
                self.diagnostics
                    .queued_drain_steps
                    .fetch_add(1, Ordering::Relaxed);
                let batch = completion
                    .draining_queued_batch
                    .as_mut()
                    .expect("stale queued batch remains owned during cleanup");
                if let Some(request) = batch.planned.pop() {
                    if let Some(owner) = batch.manual_retry_owner.as_ref().map(Arc::clone) {
                        self.release_canceled_manual_retry(&request.key, &owner);
                    }
                } else {
                    if batch.automatic_retry.is_some() {
                        self.deferred_retry_waiting_for_capacity = false;
                    }
                    completion.draining_queued_batch = None;
                    completion.phase = CompletionPhase::Complete;
                }
            }
            CompletionPhase::Complete => {
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                if let Some(completed) = completion.prepared_completion_completed.take() {
                    let _ = completed.send(());
                }
                #[cfg(feature = "bench-internals")]
                if let Some(signal) = completion.tile_completion_signal.take() {
                    signal.complete();
                }
                if !self.live_leases.is_empty() {
                    self.planning = Some(PlanningSession::new());
                }
                return;
            }
        }
        self.completion = Some(completion);
    }

    fn restart_planning(&mut self) {
        // Queued work has no attempt identity yet. Discard it immediately so a
        // demand update cannot start obsolete I/O while the replacement plan
        // is being expanded in bounded turns.
        self.retire_queued_work();
        self.planning_commit = None;
        if self.live_leases.is_empty() {
            self.planning = None;
            self.begin_planning_commit(PlannedDemandSet {
                next: FxHashMap::default(),
                order: Vec::new(),
                rejected_regions: Vec::new(),
                rejected: false,
            });
        } else {
            self.planning = Some(PlanningSession::new());
        }
    }

    fn advance_planning_turn(&mut self) {
        if self.planning_commit.is_some() {
            self.advance_planning_commit_turn();
            return;
        }
        let Some(mut planning) = self.planning.take() else {
            return;
        };
        let desired_limit = self
            .config
            .max_desired_tiles()
            .expect("validated desired-tile authorization");
        let mut remaining = self.config.max_work_units_per_turn;

        loop {
            if planning.phase == PlanningPhase::Complete {
                break;
            }
            if remaining == 0 {
                break;
            }
            if planning.visible_finalize.is_some() {
                remaining -= 1;
                self.advance_visible_finalize(&mut planning);
                continue;
            }
            if planning.phase != PlanningPhase::Visible
                && planning.planned.next.len() >= desired_limit
            {
                remaining -= 1;
                planning.phase = planning.phase.next();
                planning.after_lease = None;
                planning.current_lease = None;
                planning.cursor = None;
                continue;
            }
            if planning.current_lease.is_none() {
                // Selecting a lease and constructing even an empty/error cursor
                // are planner visits and therefore consume turn fuel.
                remaining -= 1;
                self.select_planning_lease(&mut planning);
                continue;
            }
            remaining -=
                self.advance_current_planning_cursor(&mut planning, remaining, desired_limit);
        }

        if planning.phase == PlanningPhase::Complete {
            self.begin_planning_commit(planning.planned);
        } else {
            self.diagnostics
                .planning_yields
                .fetch_add(1, Ordering::Relaxed);
            self.planning = Some(planning);
        }
    }

    fn select_planning_lease(&self, planning: &mut PlanningSession<ColumnKey>) {
        let next = match planning.after_lease {
            Some(after) => self.live_leases.range((Excluded(after), Unbounded)).next(),
            None => self.live_leases.iter().next(),
        };
        let Some((&lease_id, demand)) = next else {
            planning.phase = planning.phase.next();
            planning.after_lease = None;
            planning.cursor = None;
            return;
        };
        if planning.rejected_leases.contains(&lease_id) {
            planning.after_lease = Some(lease_id);
            return;
        }
        let demand = Arc::clone(demand);
        planning.current_lease = Some(lease_id);
        let priority = planning
            .phase
            .priority()
            .expect("a complete planning phase has no cursor");
        match DemandPlanningCursor::new(
            Arc::clone(&demand),
            self.row_count,
            self.config.shape,
            priority,
            self.config.max_tiles,
            Arc::clone(&self.diagnostics.planning_projection_visits),
        ) {
            Ok(cursor) => planning.cursor = Some(cursor),
            Err(_) => Self::begin_reject_planning_lease(planning, lease_id),
        }
    }

    fn advance_current_planning_cursor(
        &self,
        planning: &mut PlanningSession<ColumnKey>,
        fuel: usize,
        desired_limit: usize,
    ) -> usize {
        let lease_id = planning
            .current_lease
            .expect("an initialized cursor has a lease");
        let chunk = match planning
            .cursor
            .as_mut()
            .expect("planning cursor was initialized")
            .advance(fuel)
        {
            Ok(chunk) => chunk,
            Err(_) => {
                Self::begin_reject_planning_lease(planning, lease_id);
                return 1;
            }
        };
        let consumed = chunk.expanded.max(1);
        let mut requests = chunk.requests;
        for request in &mut requests {
            request.lease_ordinal = lease_id;
        }
        self.merge_planning_requests(planning, requests, desired_limit);
        if chunk.complete {
            planning.cursor = None;
            if planning.phase == PlanningPhase::Visible {
                planning.visible_finalize = Some(VisibleFinalize {
                    lease_id,
                    phase: VisibleFinalizePhase::Preflight,
                    cursor: 0,
                    promoted: 0,
                    rejected: false,
                });
            } else {
                planning.after_lease = Some(lease_id);
                planning.current_lease = None;
            }
        }
        consumed
    }

    fn merge_planning_requests(
        &self,
        planning: &mut PlanningSession<ColumnKey>,
        requests: Vec<PlannedRequest<ColumnKey>>,
        desired_limit: usize,
    ) {
        if planning.phase == PlanningPhase::Visible {
            for request in requests {
                let key = request.key.clone();
                planning
                    .visible_scratch
                    .entry(key.clone())
                    .and_modify(|existing| {
                        if priority_rank(request.priority) < priority_rank(existing.priority) {
                            *existing = request.clone();
                        }
                    })
                    .or_insert_with(|| {
                        planning.visible_order.push_back(key);
                        request
                    });
            }
            return;
        }
        for request in requests {
            if let Some(existing) = planning.planned.next.get_mut(&request.key) {
                self.diagnostics
                    .deduplicated_requests
                    .fetch_add(1, Ordering::Relaxed);
                if priority_rank(request.priority) < priority_rank(existing.priority) {
                    *existing = request;
                }
            } else if planning.planned.next.len() < desired_limit {
                planning.planned.order.push(request.key.clone());
                planning.planned.next.insert(request.key.clone(), request);
            }
        }
    }

    fn advance_visible_finalize(&self, planning: &mut PlanningSession<ColumnKey>) {
        let mut finalize = planning
            .visible_finalize
            .take()
            .expect("visible finalization was selected");
        match finalize.phase {
            VisibleFinalizePhase::Preflight => {
                if let Some(key) = planning.visible_order.get(finalize.cursor) {
                    finalize.cursor += 1;
                    if !planning.planned.next.contains_key(key) {
                        finalize.promoted += 1;
                    }
                } else {
                    finalize.phase = VisibleFinalizePhase::Decide;
                }
            }
            VisibleFinalizePhase::Decide => {
                if planning
                    .planned
                    .next
                    .len()
                    .checked_add(finalize.promoted)
                    .is_none_or(|count| count > self.config.max_tiles)
                {
                    finalize.rejected = true;
                    planning.planned.rejected = true;
                    finalize.phase = VisibleFinalizePhase::RejectRegions;
                    finalize.cursor = 0;
                } else {
                    finalize.phase = VisibleFinalizePhase::Promote;
                }
            }
            VisibleFinalizePhase::Promote => {
                if let Some(key) = planning.visible_order.pop_front() {
                    let request = planning
                        .visible_scratch
                        .remove(&key)
                        .expect("visible order points at visible scratch");
                    match planning.planned.next.entry(key) {
                        std::collections::hash_map::Entry::Occupied(_) => {
                            self.diagnostics
                                .deduplicated_requests
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            planning.planned.order.push(entry.key().clone());
                            entry.insert(request);
                        }
                    }
                } else {
                    finalize.phase = VisibleFinalizePhase::Complete;
                }
            }
            VisibleFinalizePhase::RejectRegions => {
                let demand = self
                    .live_leases
                    .get(&finalize.lease_id)
                    .expect("live demand cannot change during a planning turn");
                if let Some(region) = demand.visible().regions().get(finalize.cursor) {
                    finalize.cursor += 1;
                    planning.planned.rejected_regions.push(*region);
                } else {
                    finalize.phase = VisibleFinalizePhase::RejectScratch;
                }
            }
            VisibleFinalizePhase::RejectScratch => {
                if let Some(key) = planning.visible_order.pop_front() {
                    planning.visible_scratch.remove(&key);
                } else {
                    finalize.phase = VisibleFinalizePhase::Complete;
                }
            }
            VisibleFinalizePhase::Complete => {
                debug_assert!(planning.visible_scratch.is_empty());
                if finalize.rejected {
                    planning.rejected_leases.insert(finalize.lease_id);
                }
                planning.cursor = None;
                planning.after_lease = Some(finalize.lease_id);
                planning.current_lease = None;
                return;
            }
        }
        planning.visible_finalize = Some(finalize);
    }

    fn begin_reject_planning_lease(planning: &mut PlanningSession<ColumnKey>, lease_id: u64) {
        planning.cursor = None;
        planning.visible_finalize = Some(VisibleFinalize {
            lease_id,
            phase: VisibleFinalizePhase::RejectRegions,
            cursor: 0,
            promoted: 0,
            rejected: true,
        });
        planning.planned.rejected = true;
    }

    fn begin_planning_commit(&mut self, planned: PlannedDemandSet<ColumnKey>) {
        let base_snapshot = self.snapshot.load_full();
        let budget_changed = !base_snapshot.has_same_budget_regions(&planned.rejected_regions);
        self.planning_commit = Some(PlanningCommit {
            phase: PlanningCommitPhase::DiffRemoved,
            previous: Arc::clone(&self.desired),
            previous_order: Arc::clone(&self.desired_order),
            next: Arc::new(planned.next),
            next_order: Arc::new(planned.order),
            rejected_regions: Arc::new(planned.rejected_regions),
            rejected: planned.rejected,
            cursor: 0,
            transaction: Some(base_snapshot.transaction()),
            base_snapshot,
            candidate_snapshot: None,
            budget_builder: None,
            touched_keys: Vec::new(),
            material_changed: budget_changed,
            material_diff: MaterialDiffCursor::default(),
            highest_waiting_rank: None,
            cancel_after_batch: None,
            cancel_batch: None,
            stale_origin_pins: FxHashMap::default(),
            pending_batches: VecDeque::new(),
        });
    }

    fn advance_planning_commit_turn(&mut self) {
        let Some(mut commit) = self.planning_commit.take() else {
            return;
        };
        let fuel = self.config.max_work_units_per_turn;
        for _ in 0..fuel {
            self.diagnostics
                .planning_commit_steps
                .fetch_add(1, Ordering::Relaxed);
            self.advance_one_planning_commit_step(&mut commit);
            if commit.phase == PlanningCommitPhase::Complete {
                return;
            }
        }
        self.planning_commit = Some(commit);
    }

    /// Advances one diff, cancellation, snapshot, budget-index, or scheduling
    /// unit without exposing a partially installed demand policy.
    #[allow(clippy::too_many_lines)]
    fn advance_one_planning_commit_step(
        &mut self,
        commit: &mut PlanningCommit<CellInput, RowKey, ColumnKey>,
    ) {
        match commit.phase {
            PlanningCommitPhase::DiffRemoved => {
                let Some(key) = commit.previous_order.get(commit.cursor) else {
                    commit.phase = PlanningCommitPhase::DiffAdded;
                    commit.cursor = 0;
                    return;
                };
                commit.cursor += 1;
                if !commit.next.contains_key(key) {
                    commit
                        .transaction
                        .as_mut()
                        .expect("commit transaction is live")
                        .without_active_key(key);
                    commit.touched_keys.push(key.clone());
                }
            }
            PlanningCommitPhase::DiffAdded => {
                let Some(key) = commit.next_order.get(commit.cursor) else {
                    commit.phase = PlanningCommitPhase::InspectDesired;
                    commit.cursor = 0;
                    return;
                };
                commit.cursor += 1;
                if !commit.previous.contains_key(key) {
                    commit
                        .transaction
                        .as_mut()
                        .expect("commit transaction is live")
                        .with_key_loading(key);
                    commit.touched_keys.push(key.clone());
                }
            }
            PlanningCommitPhase::InspectDesired => {
                let Some(key) = commit.next_order.get(commit.cursor) else {
                    commit.phase = PlanningCommitPhase::CancelBatches;
                    commit.cursor = 0;
                    return;
                };
                commit.cursor += 1;
                let request = commit
                    .next
                    .get(key)
                    .expect("planned order points at a planned request")
                    .clone();
                if let Some(payload) = self.cache.get(key) {
                    self.diagnostics.cache_hits.fetch_add(1, Ordering::Relaxed);
                    commit
                        .transaction
                        .as_mut()
                        .expect("commit transaction is live")
                        .with_payload(payload);
                    return;
                }
                self.diagnostics
                    .cache_misses
                    .fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "test-introspection")]
                self.diagnostics
                    .stale_reuse_probes
                    .fetch_add(1, Ordering::Relaxed);
                if let Some(origin) = self.cache.stale_origin_key(key) {
                    commit
                        .stale_origin_pins
                        .entry(origin)
                        .and_modify(|priority| {
                            if priority_rank(request.priority) < priority_rank(*priority) {
                                *priority = request.priority;
                            }
                        })
                        .or_insert(request.priority);
                }
                if let Some(payload) = self.cache.get_stale_equivalent(key) {
                    self.diagnostics.stale_hits.fetch_add(1, Ordering::Relaxed);
                    commit
                        .transaction
                        .as_mut()
                        .expect("commit transaction is live")
                        .with_stale_payload(key, payload);
                }
                if !self.metadata.latest_attempts.contains_key(key)
                    && !self.metadata.failed_keys.contains_key(key)
                    && !self.metadata.scheduled_retries.contains_key(key)
                {
                    let rank = priority_rank(request.priority);
                    commit.highest_waiting_rank = Some(
                        commit
                            .highest_waiting_rank
                            .map_or(rank, |current| current.min(rank)),
                    );
                    append_pending_batch(
                        &mut commit.pending_batches,
                        request,
                        self.config.max_batch_tiles,
                    );
                }
            }
            PlanningCommitPhase::CancelBatches => {
                if let Some(batch) = commit.cancel_batch.as_mut() {
                    if batch.removing_attempts {
                        let Some(request) = batch.requests.get(batch.member) else {
                            commit.cancel_batch = None;
                            return;
                        };
                        batch.member += 1;
                        let manual_retry_owner = batch.manual_retry_owner.as_ref().map(Arc::clone);
                        if self.metadata.latest_attempts.get(&request.key).copied()
                            == Some(request.attempt_generation)
                        {
                            let removed_scheduled = self.mutate_metadata(|metadata| {
                                metadata.latest_attempts.remove_mut(&request.key);
                                if let Some(owner) = manual_retry_owner.as_ref() {
                                    remove_manual_retry_owner(metadata, &request.key, owner);
                                    metadata.failed_keys.remove_mut(&request.key);
                                    remove_scheduled_retry_roots(metadata, &request.key)
                                } else {
                                    false
                                }
                            });
                            if removed_scheduled {
                                self.rearm_retry_wait();
                            }
                            if manual_retry_owner.is_some() {
                                self.deferred_retry_waiting_for_capacity = false;
                            }
                        }
                        return;
                    }
                    if let Some(request) = batch.requests.get(batch.member) {
                        batch.member += 1;
                        batch.every_member_obsolete &= !commit.next.contains_key(&request.key);
                        batch.any_member_currently_visible |= commit
                            .next
                            .get(&request.key)
                            .is_some_and(|planned| planned.priority == DemandPriority::Visible);
                        batch.any_member_started_visible |=
                            request.priority == DemandPriority::Visible;
                        return;
                    }
                    let obsolete_speculation = batch.every_member_obsolete
                        && !batch.any_member_currently_visible
                        && !batch.any_member_started_visible;
                    if (obsolete_speculation || batch.preempted)
                        && !batch.cancellation.is_cancelled()
                    {
                        batch.cancellation.cancel();
                        self.diagnostics
                            .canceled_requests
                            .fetch_add(1, Ordering::Relaxed);
                        if batch.preempted {
                            batch.member = 0;
                            batch.removing_attempts = true;
                            return;
                        }
                    }
                    commit.cancel_batch = None;
                    return;
                }
                let next_batch = match commit.cancel_after_batch {
                    Some(after) => self
                        .active_batches
                        .range((Excluded(after), Unbounded))
                        .next(),
                    None => self.active_batches.iter().next(),
                };
                let Some((&batch_id, batch)) = next_batch else {
                    commit.phase = PlanningCommitPhase::RebuildRows;
                    return;
                };
                commit.cancel_after_batch = Some(batch_id);
                let batch_rank = batch
                    .requests
                    .first()
                    .map_or(u8::MAX, |request| priority_rank(request.priority));
                commit.cancel_batch = Some(CancelBatchCursor {
                    requests: Arc::clone(&batch.requests),
                    cancellation: batch.cancellation.clone(),
                    member: 0,
                    every_member_obsolete: true,
                    any_member_currently_visible: false,
                    any_member_started_visible: false,
                    preempted: commit
                        .highest_waiting_rank
                        .is_some_and(|waiting| waiting < batch_rank),
                    removing_attempts: false,
                    manual_retry_owner: batch.manual_retry_owner.as_ref().map(Arc::clone),
                });
            }
            PlanningCommitPhase::RebuildRows => {
                let transaction = commit
                    .transaction
                    .as_mut()
                    .expect("commit transaction is live");
                if transaction.advance_one_active_mutation() {
                    #[cfg(feature = "test-introspection")]
                    self.diagnostics
                        .active_mutation_steps
                        .fetch_add(1, Ordering::Relaxed);
                    #[cfg(feature = "test-introspection")]
                    if let Some(barrier) = self.active_mutation_barrier.as_mut()
                        && !barrier.triggered
                    {
                        barrier.remaining = barrier
                            .remaining
                            .checked_sub(1)
                            .expect("armed active-mutation barrier has remaining steps");
                        barrier.triggered = barrier.remaining == 0;
                    }
                    return;
                }
                if !transaction.rebuild_one_dirty_row() {
                    commit.phase = PlanningCommitPhase::FinishSnapshot;
                }
            }
            PlanningCommitPhase::FinishSnapshot => {
                let transaction = commit
                    .transaction
                    .take()
                    .expect("commit transaction finishes exactly once");
                debug_assert!(!transaction.has_dirty_rows());
                let mut candidate = transaction.finish_rebuilt(self.revisions);
                if commit.rejected_regions.is_empty() {
                    if commit.base_snapshot.has_budget_error() {
                        candidate = candidate.without_budget_regions(self.revisions);
                    }
                    commit.candidate_snapshot = Some(candidate);
                    commit.phase = PlanningCommitPhase::CompareMaterial;
                } else if commit
                    .base_snapshot
                    .has_same_budget_regions(&commit.rejected_regions)
                {
                    // `finish_rebuilt` retains the base budget roots. An
                    // epoch-only plan therefore publishes the already-built
                    // index instead of allocating and walking an identical
                    // replacement.
                    commit.candidate_snapshot = Some(candidate);
                    commit.phase = PlanningCommitPhase::CompareMaterial;
                } else {
                    commit.candidate_snapshot = Some(candidate);
                    commit.budget_builder = Some(BudgetIndexBuildCursor::new(Arc::clone(
                        &commit.rejected_regions,
                    )));
                    commit.phase = PlanningCommitPhase::BuildBudgetIndex;
                }
                commit.cursor = 0;
            }
            PlanningCommitPhase::BuildBudgetIndex => {
                self.diagnostics
                    .budget_index_steps
                    .fetch_add(1, Ordering::Relaxed);
                let builder = commit
                    .budget_builder
                    .as_mut()
                    .expect("rejected planning commit has a budget-index builder");
                if builder.advance() {
                    let budget = commit
                        .budget_builder
                        .take()
                        .expect("completed budget-index builder remains owned")
                        .finish();
                    let candidate = commit
                        .candidate_snapshot
                        .take()
                        .expect("candidate exists while budget index is built")
                        .with_budget_index(
                            budget,
                            TableDataError::new(
                                TableErrorKind::BudgetExceeded,
                                "visible tiled demand exceeds configured resource authorization",
                            ),
                            self.revisions,
                        );
                    commit.candidate_snapshot = Some(candidate);
                    commit.phase = PlanningCommitPhase::CompareMaterial;
                }
            }
            PlanningCommitPhase::CompareMaterial => {
                if commit.material_changed {
                    commit.phase = PlanningCommitPhase::Install;
                    return;
                }
                match commit.base_snapshot.advance_material_diff(
                    commit
                        .candidate_snapshot
                        .as_ref()
                        .expect("candidate exists during material comparison"),
                    &commit.touched_keys,
                    &mut commit.material_diff,
                ) {
                    MaterialDiffProgress::Pending => {}
                    MaterialDiffProgress::Different => commit.material_changed = true,
                    MaterialDiffProgress::Complete => {
                        commit.phase = PlanningCommitPhase::Install;
                    }
                }
            }
            PlanningCommitPhase::Install => {
                if commit.rejected {
                    self.diagnostics
                        .budget_rejections
                        .fetch_add(1, Ordering::Relaxed);
                }
                self.desired = Arc::clone(&commit.next);
                self.desired_order = Arc::clone(&commit.next_order);
                self.desired_policy_revision = Arc::clone(&self.policy_revision);
                self.stale_origin_pins = Arc::new(std::mem::take(&mut commit.stale_origin_pins));
                self.diagnostics
                    .desired_tiles
                    .store(self.desired.len(), Ordering::Relaxed);
                self.diagnostics
                    .pinned_tiles
                    .store(self.desired.len(), Ordering::Relaxed);
                let mut candidate = commit
                    .candidate_snapshot
                    .take()
                    .expect("candidate exists at install");
                if commit.material_changed {
                    let Some((sequence, revisions)) = self.next_content_transition() else {
                        commit.phase = PlanningCommitPhase::Complete;
                        return;
                    };
                    candidate = candidate.with_revisions(revisions);
                    self.snapshot.store(candidate);
                    self.revisions = revisions;
                    self.change_sequence = sequence;
                    self.changes
                        .publish_unlocked(TableChangeSet::Data(DataChangeSet {
                            sequence,
                            revisions,
                            kind: DataChangeKind::Reset,
                        }));
                } else {
                    self.snapshot.store(candidate);
                }
                commit.phase = PlanningCommitPhase::PruneMetadata;
                commit.cursor = 0;
            }
            PlanningCommitPhase::PruneMetadata => {
                let Some(key) = commit.previous_order.get(commit.cursor) else {
                    commit.phase = PlanningCommitPhase::Schedule;
                    return;
                };
                commit.cursor += 1;
                if !commit.next.contains_key(key) {
                    let removed_scheduled = self.mutate_metadata(|metadata| {
                        metadata.retry_counts.remove_mut(key);
                        metadata.failed_keys.remove_mut(key);
                        metadata.manual_retry_keys.remove_mut(key);
                        metadata.deferred_retries.remove_mut(key);
                        remove_scheduled_retry_roots(metadata, key)
                    });
                    if removed_scheduled {
                        self.rearm_retry_wait();
                    }
                }
            }
            PlanningCommitPhase::Schedule => {
                let Some(batch) = commit.pending_batches.pop_front() else {
                    commit.phase = PlanningCommitPhase::Complete;
                    return;
                };
                if self.start_or_queue(batch, None, None).is_err() {
                    commit.phase = PlanningCommitPhase::Complete;
                }
            }
            PlanningCommitPhase::Complete => {}
        }
    }

    fn next_content_transition(&mut self) -> Option<(u64, DataRevisions)> {
        if self.publication_exhausted {
            return None;
        }
        let Some(sequence) = self.change_sequence.checked_add(1) else {
            self.enter_terminal(
                TableDataError::invalid("tiled source publication sequence is exhausted"),
                self.change_sequence,
                self.revisions,
            );
            return None;
        };
        let Some(content) = self.revisions.content.checked_add(1) else {
            self.enter_terminal(
                TableDataError::invalid("tiled source content revision is exhausted"),
                sequence,
                self.revisions,
            );
            return None;
        };
        let revisions = DataRevisions {
            content,
            ..self.revisions
        };
        if sequence == u64::MAX || content == u64::MAX {
            self.enter_terminal(
                TableDataError::invalid("tiled source publication counter is exhausted"),
                sequence,
                revisions,
            );
            return None;
        }
        Some((sequence, revisions))
    }

    fn enter_terminal(&mut self, error: TableDataError, sequence: u64, revisions: DataRevisions) {
        if self.publication_exhausted {
            return;
        }
        self.publication_exhausted = true;
        self.diagnostics
            .terminal_failures
            .fetch_add(1, Ordering::Relaxed);
        let snapshot = self
            .snapshot
            .load_full()
            .with_terminal_error(error, revisions);
        self.snapshot.store(snapshot);
        self.revisions = revisions;
        self.change_sequence = sequence;
        self.terminal.store(true, Ordering::Release);
        self.source_cancel.cancel();
        for batch in self.active_batches.values() {
            batch.cancellation.cancel();
        }
        self.queued.clear();
        self.queued_keys.clear();
        self.mutate_metadata(|metadata| {
            metadata.scheduled_retries = hash_map();
            metadata.retry_deadlines = ordered_map();
            metadata.deferred_retries = hash_map();
        });
        self.retry_wait = None;
        self.retry_wait_identity = None;
        self.deferred_retry_waiting_for_capacity = false;
        self.changes
            .publish_unlocked(TableChangeSet::Data(DataChangeSet {
                sequence,
                revisions,
                kind: DataChangeKind::Reset,
            }));
    }

    fn start_or_queue(
        &mut self,
        batch: Vec<PlannedRequest<ColumnKey>>,
        manual_retry_owner: Option<Arc<()>>,
        automatic_retry: Option<(TileCacheKey<ColumnKey>, u64)>,
    ) -> Result<(), Vec<PlannedRequest<ColumnKey>>> {
        if self.publication_exhausted {
            return Err(batch);
        }
        if batch.is_empty() {
            return Ok(());
        }
        debug_assert!(batch.len() <= self.config.max_batch_tiles);
        let target = match Arc::clone(&self.semaphore).try_acquire_owned() {
            Ok(permit) => {
                self.admission_start_slots = self
                    .admission_start_slots
                    .checked_add(1)
                    .expect("admission start slots fit the validated semaphore bound");
                AdmissionTarget::Start(Some(permit))
            }
            Err(_)
                if self
                    .queued
                    .len()
                    .checked_add(self.admission_queue_slots)
                    .is_some_and(|reserved| reserved < self.config.max_queued) =>
            {
                self.admission_queue_slots = self
                    .admission_queue_slots
                    .checked_add(1)
                    .expect("admission queue slots fit the validated queue bound");
                AdmissionTarget::Queue
            }
            Err(_) => return Err(batch),
        };
        self.admissions.push_back(AdmissionCursor::new(
            batch,
            target,
            Arc::clone(&self.policy_revision),
            manual_retry_owner,
            automatic_retry,
        ));
        Ok(())
    }

    /// Advances one request membership or authorization transfer so queue and
    /// start-slot ownership remain exact across cancellation and supersession.
    #[allow(clippy::too_many_lines)]
    fn advance_one_admission_step(&mut self) {
        let Some(mut admission) = self.admissions.pop_front() else {
            return;
        };
        if !Arc::ptr_eq(&self.policy_revision, &admission.policy_revision)
            && admission.phase != AdmissionPhase::CancelCleanup
        {
            admission.phase = AdmissionPhase::CancelCleanup;
        }
        match admission.phase {
            AdmissionPhase::FilterQueued => {
                if let Some(request) = admission.planned.next() {
                    let already_authorized = admission.manual_retry_owner.is_none()
                        && admission.automatic_retry.is_none()
                        && (self.metadata.latest_attempts.contains_key(&request.key)
                            || self.metadata.manual_retry_keys.contains_key(&request.key)
                            || self.metadata.failed_keys.contains_key(&request.key)
                            || self.metadata.scheduled_retries.contains_key(&request.key));
                    if !self.queued_keys.contains(&request.key) && !already_authorized {
                        admission.retained.push(request);
                    } else if admission.manual_retry_owner.is_some() {
                        if !self.metadata.manual_retry_keys.contains_key(&request.key) {
                            admission.covered_queued.push_back(request);
                        }
                    } else if admission.automatic_retry.is_some()
                        && self.queued_keys.contains(&request.key)
                    {
                        admission.automatic_covered_by_queue = true;
                    }
                } else if admission.retained.is_empty() && admission.covered_queued.is_empty() {
                    match &mut admission.target {
                        AdmissionTarget::Start(permit) => {
                            self.admission_start_slots = self
                                .admission_start_slots
                                .checked_sub(1)
                                .expect("one start admission slot was reserved");
                            drop(permit.take());
                        }
                        AdmissionTarget::Queue => {
                            self.admission_queue_slots = self
                                .admission_queue_slots
                                .checked_sub(1)
                                .expect("one queue admission slot was reserved");
                        }
                    }
                    admission.phase = AdmissionPhase::Complete;
                } else if admission.manual_retry_owner.is_some() {
                    admission.manual_input =
                        VecDeque::from(std::mem::take(&mut admission.retained));
                    admission.phase = AdmissionPhase::PrepareManualMetadata;
                } else {
                    admission.phase = AdmissionPhase::FinishTarget;
                }
            }
            AdmissionPhase::PrepareManualMetadata => {
                let base_metadata = Arc::clone(&self.metadata);
                admission.metadata = Some((*base_metadata).clone());
                admission.base_metadata = Some(base_metadata);
                admission.phase = AdmissionPhase::CommitManualMetadata;
            }
            AdmissionPhase::CommitManualMetadata => {
                if let Some(request) = admission.covered_queued.pop_front() {
                    let metadata = admission
                        .metadata
                        .as_mut()
                        .expect("manual admission metadata candidate exists");
                    metadata.failed_keys.remove_mut(&request.key);
                    remove_scheduled_retry_roots(metadata, &request.key);
                    admission.covered_output.push(request);
                    admission.new_retry_count = admission.new_retry_count.saturating_add(1);
                } else if let Some(request) = admission.manual_input.pop_front() {
                    let owner = admission
                        .manual_retry_owner
                        .as_ref()
                        .expect("manual admission retains its exact owner");
                    let metadata = admission
                        .metadata
                        .as_mut()
                        .expect("manual admission metadata candidate exists");
                    let existing_owner = metadata.manual_retry_keys.get(&request.key);
                    let owner_is_available =
                        existing_owner.is_none_or(|current| Arc::ptr_eq(current, owner));
                    if owner_is_available {
                        if existing_owner.is_none() {
                            admission.new_retry_count = admission.new_retry_count.saturating_add(1);
                        }
                        metadata
                            .manual_retry_keys
                            .insert_mut(request.key.clone(), Arc::clone(owner));
                        metadata.failed_keys.remove_mut(&request.key);
                        remove_scheduled_retry_roots(metadata, &request.key);
                        admission.manual_output.push(request);
                    }
                } else {
                    admission.phase = AdmissionPhase::InstallManualMetadata;
                }
            }
            AdmissionPhase::InstallManualMetadata => {
                let base_metadata = admission
                    .base_metadata
                    .as_ref()
                    .expect("manual admission metadata base exists");
                if !Arc::ptr_eq(&self.metadata, base_metadata) {
                    admission.phase = AdmissionPhase::RebaseManualMetadata;
                } else if admission.manual_output.is_empty() && admission.covered_output.is_empty()
                {
                    admission.metadata = None;
                    admission.base_metadata = None;
                    admission.phase = AdmissionPhase::FinishTarget;
                } else {
                    self.metadata = Arc::new(
                        admission
                            .metadata
                            .take()
                            .expect("manual admission metadata installs once"),
                    );
                    admission.base_metadata = None;
                    admission.retained = std::mem::take(&mut admission.manual_output);
                    admission.manual_metadata_installed = true;
                    self.diagnostics
                        .retries
                        .fetch_add(admission.new_retry_count as u64, Ordering::Relaxed);
                    admission.new_retry_count = 0;
                    self.deferred_retry_waiting_for_capacity = false;
                    self.rearm_retry_wait();
                    admission.phase = AdmissionPhase::DrainCoveredQueued;
                }
            }
            AdmissionPhase::RebaseManualMetadata => {
                if let Some(request) = admission.manual_output.pop() {
                    let owner = admission
                        .manual_retry_owner
                        .as_ref()
                        .expect("manual admission retains its exact owner");
                    remove_manual_retry_owner(
                        admission
                            .metadata
                            .as_mut()
                            .expect("rebased manual metadata candidate exists"),
                        &request.key,
                        owner,
                    );
                    restore_retry_authorization_from_base(
                        admission
                            .metadata
                            .as_mut()
                            .expect("rebased manual metadata candidate exists"),
                        admission
                            .base_metadata
                            .as_ref()
                            .expect("rebased manual metadata base exists"),
                        &request.key,
                    );
                    admission.manual_input.push_front(request);
                } else if let Some(request) = admission.covered_output.pop() {
                    restore_retry_authorization_from_base(
                        admission
                            .metadata
                            .as_mut()
                            .expect("rebased covered metadata candidate exists"),
                        admission
                            .base_metadata
                            .as_ref()
                            .expect("rebased covered metadata base exists"),
                        &request.key,
                    );
                    admission.covered_queued.push_front(request);
                } else {
                    admission.metadata = None;
                    admission.base_metadata = None;
                    admission.new_retry_count = 0;
                    admission.phase = AdmissionPhase::PrepareManualMetadata;
                }
            }
            AdmissionPhase::DrainCoveredQueued => {
                if admission.covered_output.pop().is_none() {
                    admission.phase = AdmissionPhase::FinishTarget;
                }
            }
            AdmissionPhase::FinishTarget => {
                if admission.retained.is_empty() {
                    if admission.automatic_retry.take().is_some()
                        && !admission.automatic_covered_by_queue
                    {
                        self.deferred_retry_waiting_for_capacity = false;
                    }
                    match &mut admission.target {
                        AdmissionTarget::Start(permit) => {
                            self.admission_start_slots = self
                                .admission_start_slots
                                .checked_sub(1)
                                .expect("one start admission slot was reserved");
                            drop(permit.take());
                        }
                        AdmissionTarget::Queue => {
                            self.admission_queue_slots = self
                                .admission_queue_slots
                                .checked_sub(1)
                                .expect("one queue admission slot was reserved");
                        }
                    }
                    admission.phase = AdmissionPhase::Complete;
                } else {
                    match &mut admission.target {
                        AdmissionTarget::Start(permit) => {
                            self.admission_start_slots = self
                                .admission_start_slots
                                .checked_sub(1)
                                .expect("one start admission slot was reserved");
                            let permit = permit
                                .take()
                                .expect("start admission retains its semaphore permit");
                            self.batch_starts.push_back(BatchStartCursor::new(
                                std::mem::take(&mut admission.retained),
                                permit,
                                Arc::clone(&admission.policy_revision),
                                admission.manual_retry_owner.as_ref().map(Arc::clone),
                                admission.automatic_retry.take(),
                            ));
                            admission.phase = AdmissionPhase::Complete;
                        }
                        AdmissionTarget::Queue => {
                            match Arc::clone(&self.semaphore).try_acquire_owned() {
                                Ok(permit) => {
                                    self.admission_queue_slots = self
                                        .admission_queue_slots
                                        .checked_sub(1)
                                        .expect("one queue admission slot was reserved");
                                    self.batch_starts.push_back(BatchStartCursor::new(
                                        std::mem::take(&mut admission.retained),
                                        permit,
                                        Arc::clone(&admission.policy_revision),
                                        admission.manual_retry_owner.as_ref().map(Arc::clone),
                                        admission.automatic_retry.take(),
                                    ));
                                    admission.phase = AdmissionPhase::Complete;
                                }
                                Err(_) => {
                                    admission.member = 0;
                                    admission.phase = AdmissionPhase::MarkQueued;
                                }
                            }
                        }
                    }
                }
            }
            AdmissionPhase::MarkQueued => {
                if let Some(request) = admission.retained.get(admission.member) {
                    admission.member += 1;
                    self.queued_keys.insert(request.key.clone());
                } else if let Ok(permit) = Arc::clone(&self.semaphore).try_acquire_owned() {
                    admission.promotion_permit = Some(permit);
                    admission.member = 0;
                    admission.phase = AdmissionPhase::UnmarkQueuedForStart;
                } else {
                    self.admission_queue_slots = self
                        .admission_queue_slots
                        .checked_sub(1)
                        .expect("one queue admission slot was reserved");
                    self.queued.push_back(QueuedBatch {
                        planned: std::mem::take(&mut admission.retained),
                        policy_revision: Arc::clone(&admission.policy_revision),
                        manual_retry_owner: admission.manual_retry_owner.as_ref().map(Arc::clone),
                        automatic_retry: admission.automatic_retry.take(),
                    });
                    AtomicTiledSourceDiagnostics::update_high_water(
                        &self.diagnostics.queued_high_water,
                        self.queued.len(),
                    );
                    admission.phase = AdmissionPhase::Complete;
                }
            }
            AdmissionPhase::UnmarkQueuedForStart => {
                if let Some(request) = admission.retained.get(admission.member) {
                    admission.member += 1;
                    self.queued_keys.remove(&request.key);
                } else {
                    self.admission_queue_slots = self
                        .admission_queue_slots
                        .checked_sub(1)
                        .expect("one queue admission slot was reserved");
                    let permit = admission
                        .promotion_permit
                        .take()
                        .expect("queued admission promotion retains its permit");
                    self.batch_starts.push_back(BatchStartCursor::new(
                        std::mem::take(&mut admission.retained),
                        permit,
                        Arc::clone(&admission.policy_revision),
                        admission.manual_retry_owner.as_ref().map(Arc::clone),
                        admission.automatic_retry.take(),
                    ));
                    admission.phase = AdmissionPhase::Complete;
                }
            }
            AdmissionPhase::CancelCleanup => {
                if let Some(request) = admission.retained.pop() {
                    let key = request.key;
                    self.queued_keys.remove(&key);
                    if let Some(owner) = admission.manual_retry_owner.as_ref().map(Arc::clone) {
                        self.release_canceled_manual_retry(&key, &owner);
                    }
                } else if let Some(request) = admission.manual_output.pop() {
                    if let Some(owner) = admission.manual_retry_owner.as_ref() {
                        remove_manual_retry_owner(
                            admission
                                .metadata
                                .as_mut()
                                .expect("private manual metadata candidate exists"),
                            &request.key,
                            owner,
                        );
                        restore_retry_authorization_from_base(
                            admission
                                .metadata
                                .as_mut()
                                .expect("private manual metadata candidate exists"),
                            admission
                                .base_metadata
                                .as_ref()
                                .expect("private manual metadata base exists"),
                            &request.key,
                        );
                        let owner = Arc::clone(owner);
                        self.release_canceled_manual_retry(&request.key, &owner);
                    }
                } else if let Some(request) = admission.covered_output.pop() {
                    if !admission.manual_metadata_installed {
                        restore_retry_authorization_from_base(
                            admission
                                .metadata
                                .as_mut()
                                .expect("private covered metadata candidate exists"),
                            admission
                                .base_metadata
                                .as_ref()
                                .expect("private covered metadata base exists"),
                            &request.key,
                        );
                    }
                    if let Some(owner) = admission.manual_retry_owner.as_ref().map(Arc::clone) {
                        self.release_canceled_manual_retry(&request.key, &owner);
                    }
                } else if let Some(request) = admission
                    .manual_input
                    .pop_front()
                    .or_else(|| admission.covered_queued.pop_front())
                    .or_else(|| admission.planned.next())
                {
                    if let Some(owner) = admission.manual_retry_owner.as_ref().map(Arc::clone) {
                        self.release_canceled_manual_retry(&request.key, &owner);
                    }
                } else {
                    admission.metadata = None;
                    admission.base_metadata = None;
                    if admission.automatic_retry.is_some() {
                        self.deferred_retry_waiting_for_capacity = false;
                    }
                    match &mut admission.target {
                        AdmissionTarget::Start(permit) => {
                            self.admission_start_slots = self
                                .admission_start_slots
                                .checked_sub(1)
                                .expect("one start admission slot was reserved");
                            drop(permit.take());
                        }
                        AdmissionTarget::Queue => {
                            self.admission_queue_slots = self
                                .admission_queue_slots
                                .checked_sub(1)
                                .expect("one queue admission slot was reserved");
                        }
                    }
                    admission.phase = AdmissionPhase::Complete;
                }
            }
            AdmissionPhase::Complete => {}
        }
        if admission.phase != AdmissionPhase::Complete {
            self.admissions.push_front(admission);
        }
    }

    fn retire_queued_work(&mut self) {
        let batches = std::mem::take(&mut self.queued);
        let keys = std::mem::take(&mut self.queued_keys);
        self.deferred_retry_waiting_for_capacity = false;
        if !batches.is_empty() || !keys.is_empty() {
            self.retired_queues
                .push_back(RetiredQueueCursor::new(batches, keys));
        }
    }

    fn advance_one_retired_queue_step(&mut self) {
        let Some(mut retired) = self.retired_queues.pop_front() else {
            return;
        };
        match retired.advance() {
            RetiredQueueProgress::Pending => self.retired_queues.push_front(retired),
            RetiredQueueProgress::Key {
                key,
                manual_retry_owner,
            } => {
                if let Some(owner) = manual_retry_owner {
                    self.release_canceled_manual_retry(&key, &owner);
                }
                self.retired_queues.push_front(retired);
            }
            RetiredQueueProgress::Complete => {}
        }
    }

    /// Seals one batch member or metadata mutation per call and starts loader
    /// I/O only after the whole request/authorization transaction is current.
    #[allow(clippy::too_many_lines)]
    fn advance_one_batch_start_step(&mut self) {
        let Some(mut start) = self.batch_starts.pop_front() else {
            return;
        };
        if !Arc::ptr_eq(&self.policy_revision, &start.policy_revision) {
            start.phase = BatchStartPhase::CancelCleanup;
        }
        match start.phase {
            BatchStartPhase::ReserveAttempts => {
                let Some(first_attempt) = self.next_attempt else {
                    self.publish_unstartable_batch();
                    start.phase = BatchStartPhase::Complete;
                    return;
                };
                let Ok(additional) = u64::try_from(start.batch_len.saturating_sub(1)) else {
                    self.next_attempt = None;
                    self.publish_unstartable_batch();
                    start.phase = BatchStartPhase::Complete;
                    return;
                };
                let Some(last_attempt) = first_attempt.checked_add(additional) else {
                    self.next_attempt = None;
                    self.publish_unstartable_batch();
                    start.phase = BatchStartPhase::Complete;
                    return;
                };
                self.next_attempt = last_attempt.checked_add(1).filter(|next| *next != 0);
                start.first_attempt = Some(first_attempt);
                start.phase = BatchStartPhase::SealRequests;
            }
            BatchStartPhase::SealRequests => {
                if let Some(request) = start.planned.next() {
                    let offset =
                        u64::try_from(start.cursor).expect("reserved batch member offset fits u64");
                    start.cursor += 1;
                    let demand_epoch = self
                        .live_leases
                        .get(&request.lease_ordinal)
                        .map_or(request.demand_epoch, |demand| demand.epoch());
                    start.requests.push(TileRequest {
                        demand_epoch,
                        attempt_generation: start
                            .first_attempt
                            .expect("batch attempt range was reserved")
                            + offset,
                        key: request.key,
                        priority: request.priority,
                        rows: request.rows,
                    });
                } else {
                    debug_assert_eq!(start.requests.len(), start.batch_len);
                    start.phase = BatchStartPhase::PrepareMetadata;
                }
            }
            BatchStartPhase::PrepareMetadata => {
                let base_metadata = Arc::clone(&self.metadata);
                start.metadata = Some((*base_metadata).clone());
                start.base_metadata = Some(base_metadata);
                start.cursor = 0;
                start.phase = BatchStartPhase::CommitAttempts;
            }
            BatchStartPhase::CommitAttempts => {
                if let Some(request) = start.requests.get(start.cursor) {
                    start.cursor += 1;
                    let metadata = start
                        .metadata
                        .as_mut()
                        .expect("batch metadata candidate exists");
                    metadata
                        .latest_attempts
                        .insert_mut(request.key.clone(), request.attempt_generation);
                    if let Some((automatic_key, failed_attempt)) = start.automatic_retry.as_ref()
                        && automatic_key == &request.key
                    {
                        let schedule_is_current = metadata
                            .scheduled_retries
                            .get(automatic_key)
                            .is_some_and(|retry| retry.failed_attempt == *failed_attempt);
                        if !schedule_is_current
                            || metadata.manual_retry_keys.contains_key(automatic_key)
                        {
                            start.phase = BatchStartPhase::CancelCleanup;
                            start.cursor = 0;
                            self.batch_starts.push_front(start);
                            return;
                        }
                        metadata.failed_keys.remove_mut(automatic_key);
                        remove_scheduled_retry_roots(metadata, automatic_key);
                    }
                } else {
                    start.phase = BatchStartPhase::InstallAttempts;
                }
            }
            BatchStartPhase::RebaseAttempts => {
                if let Some(request) = start.requests.get(start.cursor) {
                    start.cursor += 1;
                    let metadata = start
                        .metadata
                        .as_mut()
                        .expect("rebased batch metadata candidate exists");
                    metadata.latest_attempts.remove_mut(&request.key);
                    if start
                        .automatic_retry
                        .as_ref()
                        .is_some_and(|(key, _)| key == &request.key)
                    {
                        restore_retry_authorization_from_base(
                            metadata,
                            start
                                .base_metadata
                                .as_ref()
                                .expect("rebased batch metadata base exists"),
                            &request.key,
                        );
                    }
                } else {
                    start.metadata = None;
                    start.base_metadata = None;
                    start.phase = BatchStartPhase::PrepareMetadata;
                }
            }
            BatchStartPhase::InstallAttempts => {
                let base_metadata = start
                    .base_metadata
                    .as_ref()
                    .expect("batch metadata base exists");
                if !Arc::ptr_eq(&self.metadata, base_metadata) {
                    start.cursor = 0;
                    start.phase = BatchStartPhase::RebaseAttempts;
                } else {
                    self.metadata = Arc::new(
                        start
                            .metadata
                            .take()
                            .expect("sealed batch metadata installs once"),
                    );
                    start.base_metadata = None;
                    start.attempts_installed = true;
                    start.cursor = 0;
                    if start.manual_retry_owner.is_some() {
                        start.phase = BatchStartPhase::ActivateManualRetry;
                    } else {
                        if start.automatic_retry.take().is_some() {
                            self.diagnostics.retries.fetch_add(1, Ordering::Relaxed);
                            self.deferred_retry_waiting_for_capacity = false;
                            self.rearm_retry_wait();
                        }
                        let requests = Arc::new(std::mem::take(&mut start.requests));
                        let permit = start
                            .permit
                            .take()
                            .expect("sealed batch retains its permit");
                        self.spawn_sealed_batch(
                            requests,
                            permit,
                            Arc::clone(&start.policy_revision),
                            None,
                        );
                        start.phase = BatchStartPhase::Complete;
                    }
                }
            }
            BatchStartPhase::ActivateManualRetry => {
                if let Some(request) = start.requests.get(start.cursor) {
                    start.cursor += 1;
                    let owner = start
                        .manual_retry_owner
                        .as_ref()
                        .expect("manual batch start retains its exact owner");
                    if !self
                        .metadata
                        .manual_retry_keys
                        .get(&request.key)
                        .is_some_and(|current| Arc::ptr_eq(current, owner))
                    {
                        start.phase = BatchStartPhase::CancelCleanup;
                        start.cursor = 0;
                        self.batch_starts.push_front(start);
                        return;
                    }
                    let removed_scheduled = self.mutate_metadata(|metadata| {
                        metadata.failed_keys.remove_mut(&request.key);
                        remove_scheduled_retry_roots(metadata, &request.key)
                    });
                    if removed_scheduled {
                        self.rearm_retry_wait();
                    }
                } else {
                    start.phase = BatchStartPhase::Spawn;
                }
            }
            BatchStartPhase::Spawn => {
                let requests = Arc::new(std::mem::take(&mut start.requests));
                let permit = start
                    .permit
                    .take()
                    .expect("sealed batch retains its permit");
                self.spawn_sealed_batch(
                    requests,
                    permit,
                    Arc::clone(&start.policy_revision),
                    start.manual_retry_owner.as_ref().map(Arc::clone),
                );
                start.phase = BatchStartPhase::Complete;
            }
            BatchStartPhase::CancelCleanup => {
                if let Some(request) = start.requests.pop() {
                    if start.attempts_installed {
                        let manual_owner = start.manual_retry_owner.as_ref().map(Arc::clone);
                        let removed_scheduled = self.mutate_metadata(|metadata| {
                            if metadata.latest_attempts.get(&request.key).copied()
                                == Some(request.attempt_generation)
                            {
                                metadata.latest_attempts.remove_mut(&request.key);
                            }
                            if let Some(owner) = manual_owner.as_ref() {
                                remove_manual_retry_owner(metadata, &request.key, owner);
                                metadata.failed_keys.remove_mut(&request.key);
                                remove_scheduled_retry_roots(metadata, &request.key)
                            } else {
                                false
                            }
                        });
                        if removed_scheduled {
                            self.rearm_retry_wait();
                        }
                        if manual_owner.is_some() {
                            self.deferred_retry_waiting_for_capacity = false;
                        }
                    } else {
                        if let Some(metadata) = start.metadata.as_mut() {
                            metadata.latest_attempts.remove_mut(&request.key);
                            if start
                                .automatic_retry
                                .as_ref()
                                .is_some_and(|(key, _)| key == &request.key)
                            {
                                restore_retry_authorization_from_base(
                                    metadata,
                                    start
                                        .base_metadata
                                        .as_ref()
                                        .expect("cancelled automatic metadata base exists"),
                                    &request.key,
                                );
                            }
                        }
                        if let Some(owner) = start.manual_retry_owner.as_ref().map(Arc::clone) {
                            self.release_canceled_manual_retry(&request.key, &owner);
                        }
                    }
                } else if let Some(request) = start.planned.next() {
                    if let Some(owner) = start.manual_retry_owner.as_ref().map(Arc::clone) {
                        self.release_canceled_manual_retry(&request.key, &owner);
                    }
                } else {
                    start.metadata = None;
                    start.base_metadata = None;
                    if start.automatic_retry.take().is_some() {
                        self.deferred_retry_waiting_for_capacity = false;
                    }
                    start.phase = BatchStartPhase::Complete;
                }
            }
            BatchStartPhase::Complete => {}
        }
        if start.phase != BatchStartPhase::Complete {
            self.batch_starts.push_front(start);
        }
    }

    fn spawn_sealed_batch(
        &mut self,
        requests: Arc<Vec<TileRequest<ColumnKey>>>,
        permit: OwnedSemaphorePermit,
        policy_revision: Arc<()>,
        manual_retry_owner: Option<Arc<()>>,
    ) {
        let first_attempt = requests
            .first()
            .expect("sealed loader batch is nonempty")
            .attempt_generation;
        let loader_batch = TileRequestBatch {
            requests: Arc::clone(&requests),
        };
        let cancellation = CancellationToken::new();
        self.active_batches.insert(
            first_attempt,
            ActiveBatch {
                requests: Arc::clone(&requests),
                cancellation: cancellation.clone(),
                manual_retry_owner: manual_retry_owner.as_ref().map(Arc::clone),
            },
        );
        self.diagnostics
            .request_starts
            .fetch_add(1, Ordering::Relaxed);
        self.diagnostics
            .tiles_requested
            .fetch_add(requests.len() as u64, Ordering::Relaxed);
        self.diagnostics
            .coalesced_requests
            .fetch_add(requests.len().saturating_sub(1) as u64, Ordering::Relaxed);
        let in_flight = self.diagnostics.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        AtomicTiledSourceDiagnostics::update_high_water(
            &self.diagnostics.in_flight_high_water,
            in_flight,
        );

        let loader = Arc::clone(&self.loader);
        let commands = self.command_tx.clone();
        let source_cancel = self.source_cancel.clone();
        #[cfg(feature = "test-introspection")]
        let diagnostics = Arc::clone(&self.diagnostics);
        self.runtime.spawn_supervised(
            format!("kui-table-tile-batch-{first_attempt}"),
            move |runtime_cancel| async move {
                let load = loader.load(loader_batch, cancellation.clone());
                tokio::pin!(load);
                let result = tokio::select! {
                    () = source_cancel.cancelled() => {
                        cancellation.cancel();
                        return Ok::<(), String>(());
                    }
                    () = runtime_cancel.cancelled() => {
                        cancellation.cancel();
                        return Ok(());
                    }
                    () = cancellation.cancelled() => {
                        Err(TableDataError::new(TableErrorKind::Permanent, "tile request cancelled"))
                    }
                    result = &mut load => result,
                };
                let completion = WorkerCommand::BatchFinished(BatchCompletion {
                    requests,
                    result,
                    permit,
                    policy_revision,
                    manual_retry_owner,
                });
                #[cfg(feature = "test-introspection")]
                let _send_wait = CompletionSendWaitGuard::new(diagnostics);
                tokio::select! {
                    biased;
                    () = source_cancel.cancelled() => Ok(()),
                    () = runtime_cancel.cancelled() => Ok(()),
                    sent = commands.send(completion) => match sent {
                        Ok(()) => Ok(()),
                        Err(_) if source_cancel.is_cancelled() || runtime_cancel.is_cancelled() => Ok(()),
                        Err(_) => Err("tiled worker command channel closed".to_owned()),
                    },
                }?;
                Ok(())
            },
        );
    }

    fn publish_unstartable_batch(&mut self) {
        if let Some((sequence, revisions)) = self.next_content_transition() {
            self.enter_terminal(
                TableDataError::invalid("tiled source attempt id space is exhausted"),
                sequence,
                revisions,
            );
        }
    }

    fn begin_completion_apply(
        &mut self,
        validated: Vec<ValidatedTile<CellInput, RowKey, ColumnKey>>,
        policy_revision: Arc<()>,
    ) -> Option<CompletionApply<CellInput, RowKey, ColumnKey>> {
        let validated: Arc<[ValidatedTile<CellInput, RowKey, ColumnKey>]> = validated.into();
        if validated.is_empty() {
            return None;
        }
        let base_snapshot = self.snapshot.load_full();
        let base_metadata = Arc::clone(&self.metadata);
        Some(CompletionApply {
            phase: CompletionApplyPhase::SelectTile,
            validated,
            validated_cursor: 0,
            current_tile: None,
            cache_cursor: None,
            insertion: None,
            evictions: VecDeque::new(),
            affected_rows: VecDeque::new(),
            affected_row_set: FxHashSet::default(),
            canonical_cursor: None,
            cache: self.cache.clone(),
            canonical_rows: self.canonical_rows.clone(),
            metadata: (*base_metadata).clone(),
            base_metadata,
            transaction: Some(base_snapshot.transaction()),
            candidate_snapshot: None,
            damage: CompletionDamage::new(),
            material_diff: MaterialDiffCursor::default(),
            material_changed: false,
            desired: Arc::clone(&self.desired),
            desired_order: Arc::clone(&self.desired_order),
            stale_origin_pins: Arc::clone(&self.stale_origin_pins),
            policy_revision,
            next_stale_origin_pins: FxHashMap::default(),
            pin_cursor: 0,
            reserved_transition: None,
            eviction_count: 0,
            budget_rejection_count: 0,
            recover_budget_failures: false,
            recovery_cursor: 0,
            base_snapshot,
        })
    }

    fn rebase_completion_apply(
        &mut self,
        apply: &mut CompletionApply<CellInput, RowKey, ColumnKey>,
    ) {
        let validated = Arc::clone(&apply.validated);
        let base_snapshot = self.snapshot.load_full();
        let base_metadata = Arc::clone(&self.metadata);
        *apply = CompletionApply {
            phase: CompletionApplyPhase::SelectTile,
            validated,
            validated_cursor: 0,
            current_tile: None,
            cache_cursor: None,
            insertion: None,
            evictions: VecDeque::new(),
            affected_rows: VecDeque::new(),
            affected_row_set: FxHashSet::default(),
            canonical_cursor: None,
            cache: self.cache.clone(),
            canonical_rows: self.canonical_rows.clone(),
            metadata: (*base_metadata).clone(),
            base_metadata,
            transaction: Some(base_snapshot.transaction()),
            candidate_snapshot: None,
            damage: CompletionDamage::new(),
            material_diff: MaterialDiffCursor::default(),
            material_changed: false,
            desired: Arc::clone(&self.desired),
            desired_order: Arc::clone(&self.desired_order),
            stale_origin_pins: Arc::clone(&self.stale_origin_pins),
            policy_revision: Arc::clone(&self.policy_revision),
            next_stale_origin_pins: FxHashMap::default(),
            pin_cursor: 0,
            reserved_transition: None,
            eviction_count: 0,
            budget_rejection_count: 0,
            recover_budget_failures: false,
            recovery_cursor: 0,
            base_snapshot,
        };
    }

    /// Applies one cache, canonical-row, active-index, material-diff, or
    /// publication step while retaining a private completion transaction.
    #[allow(clippy::too_many_lines)]
    fn advance_completion_apply(
        &mut self,
        apply: &mut CompletionApply<CellInput, RowKey, ColumnKey>,
    ) -> bool {
        match apply.phase {
            CompletionApplyPhase::SelectTile => {
                let Some(tile) = apply.validated.get(apply.validated_cursor) else {
                    apply.phase = CompletionApplyPhase::RecomputePins;
                    return false;
                };
                apply.validated_cursor += 1;
                if tile.request.key.data_generation != self.data_generation
                    || self
                        .metadata
                        .latest_attempts
                        .get(&tile.request.key)
                        .copied()
                        != Some(tile.request.attempt_generation)
                    || (!apply.desired.contains_key(&tile.request.key)
                        && tile.request.priority != DemandPriority::Visible)
                {
                    return false;
                }
                let tile = ValidatedTile {
                    request: tile.request.clone(),
                    payload: Arc::clone(&tile.payload),
                };
                apply.metadata.retry_counts.remove_mut(&tile.request.key);
                apply.metadata.failed_keys.remove_mut(&tile.request.key);
                remove_scheduled_retry_roots(&mut apply.metadata, &tile.request.key);
                apply.cache_cursor = Some(apply.cache.begin_insert(Arc::clone(&tile.payload)));
                apply.current_tile = Some(tile);
                apply.phase = CompletionApplyPhase::AdmitTile;
            }
            CompletionApplyPhase::AdmitTile => {
                let desired = &apply.desired;
                let stale_origin_pins = &apply.stale_origin_pins;
                let complete = apply
                    .cache_cursor
                    .as_mut()
                    .expect("cache admission cursor exists")
                    .advance(&|key| match (
                        desired.get(key).map(|request| request.priority),
                        stale_origin_pins.get(key).copied(),
                    ) {
                        (Some(desired), Some(stale)) => {
                            Some(if priority_rank(desired) <= priority_rank(stale) {
                                desired
                            } else {
                                stale
                            })
                        }
                        (Some(priority), None) | (None, Some(priority)) => Some(priority),
                        (None, None) => None,
                    });
                if !complete {
                    return false;
                }
                let mut insertion = apply
                    .cache_cursor
                    .take()
                    .expect("completed cache admission cursor exists")
                    .install(&mut apply.cache)
                    .expect("private cache candidate retains its revision during admission");
                if let Some(error) = insertion.error.clone() {
                    if let Some((sequence, revisions)) = self.next_content_transition() {
                        self.enter_terminal(error, sequence, revisions);
                    }
                    apply.phase = CompletionApplyPhase::Complete;
                    return true;
                }
                let evicted = std::mem::take(&mut insertion.evicted);
                apply.eviction_count = apply
                    .eviction_count
                    .checked_add(evicted.len() as u64)
                    .expect("cache eviction diagnostic count cannot overflow");
                apply.recover_budget_failures = !evicted.is_empty();
                apply.evictions = VecDeque::from(evicted);
                apply.insertion = Some(insertion);
                apply.phase = CompletionApplyPhase::ApplyEvictions;
            }
            CompletionApplyPhase::ApplyEvictions => {
                if let Some(payload) = apply.evictions.pop_front() {
                    apply
                        .transaction
                        .as_mut()
                        .expect("completion snapshot transaction is live")
                        .without_cached_payload(&payload);
                    apply.damage.record_key(&payload.key, payload.rows);
                    let identity = (payload.key.data_generation, payload.key.coordinate.row_tile);
                    if apply.affected_row_set.insert(identity) {
                        apply.affected_rows.push_back(identity);
                    }
                    return false;
                }
                if apply
                    .insertion
                    .as_ref()
                    .is_some_and(|insertion| insertion.inserted)
                {
                    let payload = &apply
                        .current_tile
                        .as_ref()
                        .expect("admitted completion tile exists")
                        .payload;
                    let identity = (payload.key.data_generation, payload.key.coordinate.row_tile);
                    if apply.affected_row_set.insert(identity) {
                        apply.affected_rows.push_back(identity);
                    }
                }
                apply.recovery_cursor = 0;
                apply.phase = if apply.recover_budget_failures {
                    CompletionApplyPhase::RecoverBudgetFailures
                } else {
                    CompletionApplyPhase::RebuildCanonical
                };
            }
            CompletionApplyPhase::RecoverBudgetFailures => {
                let Some(key) = apply.desired_order.get(apply.recovery_cursor) else {
                    apply.phase = CompletionApplyPhase::RebuildCanonical;
                    return false;
                };
                apply.recovery_cursor += 1;
                if apply.metadata.failed_keys.get(key) == Some(&TableErrorKind::BudgetExceeded) {
                    apply.metadata.failed_keys.remove_mut(key);
                    if let Some(request) = apply.desired.get(key) {
                        apply
                            .transaction
                            .as_mut()
                            .expect("completion snapshot transaction is live")
                            .with_key_loading(key);
                        apply.damage.record_key(key, request.rows);
                    }
                }
            }
            CompletionApplyPhase::RebuildCanonical => {
                if let Some(cursor) = apply.canonical_cursor.as_mut() {
                    if cursor.advance(&apply.cache, &mut apply.canonical_rows) {
                        apply.canonical_cursor = None;
                    }
                    return false;
                }
                if let Some(identity) = apply.affected_rows.pop_front() {
                    debug_assert!(apply.affected_row_set.remove(&identity));
                    apply.canonical_cursor = Some(CanonicalRebuildCursor::new(identity));
                    return false;
                }
                apply.phase = CompletionApplyPhase::ApplyTileSnapshot;
            }
            CompletionApplyPhase::ApplyTileSnapshot => {
                let tile = apply
                    .current_tile
                    .take()
                    .expect("completion tile is applied once");
                let insertion = apply
                    .insertion
                    .take()
                    .expect("completion cache result is applied once");
                if !insertion.inserted {
                    apply.budget_rejection_count = apply
                        .budget_rejection_count
                        .checked_add(1)
                        .expect("budget rejection diagnostic count cannot overflow");
                    if apply.desired.contains_key(&tile.request.key) {
                        let error = TableDataError::new(
                            TableErrorKind::BudgetExceeded,
                            "loaded tile exceeds the configured cache budget",
                        );
                        apply
                            .metadata
                            .failed_keys
                            .insert_mut(tile.request.key.clone(), TableErrorKind::BudgetExceeded);
                        let retained = apply
                            .cache
                            .get(&tile.request.key)
                            .or_else(|| apply.cache.get_stale_equivalent(&tile.request.key));
                        let transaction = apply
                            .transaction
                            .as_mut()
                            .expect("completion snapshot transaction is live");
                        if let Some(stale) = retained {
                            transaction.with_stale_payload(&tile.request.key, stale);
                        }
                        transaction.with_key_error(
                            &tile.request.key,
                            tile.request.attempt_generation,
                            error,
                        );
                        apply
                            .damage
                            .record_key(&tile.request.key, tile.request.rows);
                    }
                } else if apply.desired.contains_key(&tile.request.key) {
                    apply
                        .transaction
                        .as_mut()
                        .expect("completion snapshot transaction is live")
                        .with_payload(Arc::clone(&tile.payload));
                    apply
                        .damage
                        .record_key(&tile.request.key, tile.payload.rows);
                }
                debug_assert!(apply.affected_row_set.is_empty());
                apply.recover_budget_failures = false;
                apply.phase = CompletionApplyPhase::SelectTile;
            }
            CompletionApplyPhase::RecomputePins => {
                let Some(key) = apply.desired_order.get(apply.pin_cursor) else {
                    apply.phase = CompletionApplyPhase::RebuildSnapshot;
                    return false;
                };
                apply.pin_cursor += 1;
                let Some(request) = apply.desired.get(key) else {
                    return false;
                };
                if apply.cache.contains(key) {
                    return false;
                }
                if let Some(origin) = apply.cache.stale_origin_key(key) {
                    apply
                        .next_stale_origin_pins
                        .entry(origin)
                        .and_modify(|priority| {
                            if priority_rank(request.priority) < priority_rank(*priority) {
                                *priority = request.priority;
                            }
                        })
                        .or_insert(request.priority);
                }
            }
            CompletionApplyPhase::RebuildSnapshot => {
                let transaction = apply
                    .transaction
                    .as_mut()
                    .expect("completion snapshot transaction is live");
                if transaction.advance_one_active_mutation() {
                    return false;
                }
                if transaction.rebuild_one_dirty_row() {
                    return false;
                }
                apply.phase = CompletionApplyPhase::FinishSnapshot;
            }
            CompletionApplyPhase::FinishSnapshot => {
                let transaction = apply
                    .transaction
                    .take()
                    .expect("completion snapshot transaction finishes once");
                debug_assert!(!transaction.has_active_mutations());
                debug_assert!(!transaction.has_dirty_rows());
                apply.candidate_snapshot = Some(transaction.finish_rebuilt(self.revisions));
                apply.phase = CompletionApplyPhase::CompareMaterial;
            }
            CompletionApplyPhase::CompareMaterial => {
                if apply.damage.touched_keys.is_empty() {
                    apply.phase = CompletionApplyPhase::Install;
                    return false;
                }
                match apply.base_snapshot.advance_material_diff(
                    apply
                        .candidate_snapshot
                        .as_ref()
                        .expect("completion candidate snapshot exists"),
                    &apply.damage.touched_keys,
                    &mut apply.material_diff,
                ) {
                    MaterialDiffProgress::Pending => {}
                    MaterialDiffProgress::Different => {
                        apply.material_changed = true;
                        apply.phase = CompletionApplyPhase::Install;
                    }
                    MaterialDiffProgress::Complete => {
                        apply.phase = CompletionApplyPhase::Install;
                    }
                }
            }
            CompletionApplyPhase::WaitingForPlanning => {
                if self.planning.is_some() || self.planning_commit.is_some() {
                    return false;
                }
                self.rebase_completion_apply(apply);
            }
            CompletionApplyPhase::Install => {
                let current_snapshot = self.snapshot.load_full();
                let policy_changed = !Arc::ptr_eq(&self.policy_revision, &apply.policy_revision);
                if policy_changed && (self.planning.is_some() || self.planning_commit.is_some()) {
                    apply.phase = CompletionApplyPhase::WaitingForPlanning;
                    return false;
                }
                if !Arc::ptr_eq(&self.desired, &apply.desired)
                    || !Arc::ptr_eq(&self.stale_origin_pins, &apply.stale_origin_pins)
                    || !Arc::ptr_eq(&current_snapshot, &apply.base_snapshot)
                    || !Arc::ptr_eq(&self.metadata, &apply.base_metadata)
                    || policy_changed
                {
                    self.rebase_completion_apply(apply);
                    return false;
                }
                let mut candidate_snapshot = apply
                    .candidate_snapshot
                    .take()
                    .expect("completion candidate snapshot installs once");
                let transition = if apply.material_changed {
                    apply
                        .reserved_transition
                        .or_else(|| self.next_content_transition())
                } else {
                    None
                };
                if apply.material_changed && transition.is_none() {
                    apply.phase = CompletionApplyPhase::Complete;
                    return true;
                }
                std::mem::swap(&mut self.cache, &mut apply.cache);
                std::mem::swap(&mut self.canonical_rows, &mut apply.canonical_rows);
                self.metadata =
                    Arc::new(std::mem::replace(&mut apply.metadata, MetadataRoots::new()));
                self.rearm_retry_wait();
                self.stale_origin_pins =
                    Arc::new(std::mem::take(&mut apply.next_stale_origin_pins));
                self.diagnostics
                    .evictions
                    .fetch_add(apply.eviction_count, Ordering::Relaxed);
                self.diagnostics
                    .budget_rejections
                    .fetch_add(apply.budget_rejection_count, Ordering::Relaxed);
                self.update_cache_diagnostics();
                if let Some((sequence, revisions)) = transition {
                    candidate_snapshot = candidate_snapshot.with_revisions(revisions);
                    let damage = std::mem::replace(&mut apply.damage, CompletionDamage::new());
                    self.finish_validated_publication(
                        candidate_snapshot,
                        revisions,
                        sequence,
                        damage,
                    );
                } else {
                    self.snapshot.store(candidate_snapshot);
                }
                apply.phase = CompletionApplyPhase::Complete;
                return true;
            }
            CompletionApplyPhase::Complete => return true,
        }
        false
    }

    fn begin_error_apply(
        &mut self,
        requests: Vec<TileRequest<ColumnKey>>,
        error: TableDataError,
        policy_revision: Arc<()>,
    ) -> Option<ErrorApply<CellInput, RowKey, ColumnKey>> {
        let requests = Arc::new(requests);
        if requests.is_empty() {
            return None;
        }
        let base_snapshot = self.snapshot.load_full();
        let base_metadata = Arc::clone(&self.metadata);
        let retry_origin = (error.kind == TableErrorKind::Retryable).then(|| self.clock.now());
        let retry_samples = Vec::with_capacity(requests.len());
        Some(ErrorApply {
            phase: ErrorApplyPhase::ProcessRequest,
            requests,
            error,
            cursor: 0,
            retry_origin,
            retry_samples,
            metadata: (*base_metadata).clone(),
            base_metadata,
            transaction: Some(base_snapshot.transaction()),
            candidate_snapshot: None,
            damage: CompletionDamage::new(),
            material_diff: MaterialDiffCursor::default(),
            material_changed: false,
            desired: Arc::clone(&self.desired),
            stale_origin_pins: Arc::clone(&self.stale_origin_pins),
            policy_revision,
            reserved_transition: None,
            base_snapshot,
        })
    }

    fn rebase_error_apply(&mut self, apply: &mut ErrorApply<CellInput, RowKey, ColumnKey>) {
        let requests = Arc::clone(&apply.requests);
        let error = apply.error.clone();
        let retry_origin = apply.retry_origin;
        let retry_samples = std::mem::take(&mut apply.retry_samples);
        let base_snapshot = self.snapshot.load_full();
        let base_metadata = Arc::clone(&self.metadata);
        *apply = ErrorApply {
            phase: ErrorApplyPhase::ProcessRequest,
            requests,
            error,
            cursor: 0,
            retry_origin,
            retry_samples,
            metadata: (*base_metadata).clone(),
            base_metadata,
            transaction: Some(base_snapshot.transaction()),
            candidate_snapshot: None,
            damage: CompletionDamage::new(),
            material_diff: MaterialDiffCursor::default(),
            material_changed: false,
            desired: Arc::clone(&self.desired),
            stale_origin_pins: Arc::clone(&self.stale_origin_pins),
            policy_revision: Arc::clone(&self.policy_revision),
            reserved_transition: None,
            base_snapshot,
        };
    }

    /// Applies one retry/error metadata or snapshot step; time and jitter are
    /// sampled once before this resumable transaction can rebase.
    #[allow(clippy::too_many_lines)]
    fn advance_error_apply(
        &mut self,
        apply: &mut ErrorApply<CellInput, RowKey, ColumnKey>,
    ) -> bool {
        match apply.phase {
            ErrorApplyPhase::ProcessRequest => {
                let request_index = apply.cursor;
                let Some(request) = apply.requests.get(request_index).cloned() else {
                    apply.phase = if apply.damage.touched_keys.is_empty() {
                        ErrorApplyPhase::Install
                    } else {
                        ErrorApplyPhase::RebuildSnapshot
                    };
                    return false;
                };
                apply.cursor += 1;
                if apply.retry_samples.len() == request_index {
                    apply.retry_samples.push(None);
                }
                debug_assert!(apply.retry_samples.len() > request_index);
                if request.key.data_generation != self.data_generation
                    || !apply.desired.contains_key(&request.key)
                    || apply.metadata.latest_attempts.get(&request.key).copied()
                        != Some(request.attempt_generation)
                {
                    return false;
                }

                let retry_count = apply
                    .metadata
                    .retry_counts
                    .get(&request.key)
                    .copied()
                    .unwrap_or(0);
                if apply.error.kind == TableErrorKind::Retryable
                    && retry_count < self.config.max_retries
                {
                    let next_retry = retry_count + 1;
                    let sample = if let Some(sample) = apply.retry_samples[request_index] {
                        sample
                    } else {
                        let sample = self.jitter.sample_unit();
                        apply.retry_samples[request_index] = Some(sample);
                        sample
                    };
                    let duration = retry_backoff(
                        self.config.initial_backoff,
                        self.config.max_backoff,
                        next_retry,
                        sample,
                    );
                    let Some(deadline) = apply
                        .retry_origin
                        .expect("retryable ErrorApply captures one time origin")
                        .checked_add(duration)
                    else {
                        if let Some((sequence, revisions)) = self.next_content_transition() {
                            self.enter_terminal(
                                TableDataError::invalid("tiled retry deadline overflowed Instant"),
                                sequence,
                                revisions,
                            );
                        }
                        apply.phase = ErrorApplyPhase::Complete;
                        return true;
                    };
                    remove_scheduled_retry_roots(&mut apply.metadata, &request.key);
                    apply
                        .metadata
                        .retry_counts
                        .insert_mut(request.key.clone(), next_retry);
                    apply.metadata.failed_keys.remove_mut(&request.key);
                    apply.metadata.scheduled_retries.insert_mut(
                        request.key.clone(),
                        ScheduledRetry {
                            failed_attempt: request.attempt_generation,
                            deadline,
                        },
                    );
                    apply
                        .metadata
                        .retry_deadlines
                        .insert_mut((deadline, request.attempt_generation), request.key);
                    return false;
                }

                apply.metadata.retry_counts.remove_mut(&request.key);
                remove_scheduled_retry_roots(&mut apply.metadata, &request.key);
                apply
                    .metadata
                    .failed_keys
                    .insert_mut(request.key.clone(), apply.error.kind.clone());
                apply
                    .transaction
                    .as_mut()
                    .expect("ErrorApply snapshot transaction is live")
                    .with_key_error(
                        &request.key,
                        request.attempt_generation,
                        apply.error.clone(),
                    );
                apply.damage.record_key(&request.key, request.rows);
            }
            ErrorApplyPhase::RebuildSnapshot => {
                let transaction = apply
                    .transaction
                    .as_mut()
                    .expect("ErrorApply snapshot transaction is live");
                if transaction.advance_one_active_mutation() {
                    return false;
                }
                if transaction.rebuild_one_dirty_row() {
                    return false;
                }
                apply.phase = ErrorApplyPhase::FinishSnapshot;
            }
            ErrorApplyPhase::FinishSnapshot => {
                let transaction = apply
                    .transaction
                    .take()
                    .expect("ErrorApply snapshot transaction finishes once");
                debug_assert!(!transaction.has_active_mutations());
                debug_assert!(!transaction.has_dirty_rows());
                apply.candidate_snapshot = Some(transaction.finish_rebuilt(self.revisions));
                apply.phase = ErrorApplyPhase::CompareMaterial;
            }
            ErrorApplyPhase::CompareMaterial => {
                match apply.base_snapshot.advance_material_diff(
                    apply
                        .candidate_snapshot
                        .as_ref()
                        .expect("ErrorApply candidate snapshot exists"),
                    &apply.damage.touched_keys,
                    &mut apply.material_diff,
                ) {
                    MaterialDiffProgress::Pending => {}
                    MaterialDiffProgress::Different => {
                        apply.material_changed = true;
                        apply.phase = ErrorApplyPhase::Install;
                    }
                    MaterialDiffProgress::Complete => {
                        apply.phase = ErrorApplyPhase::Install;
                    }
                }
            }
            ErrorApplyPhase::WaitingForPlanning => {
                if self.planning.is_some() || self.planning_commit.is_some() {
                    return false;
                }
                self.rebase_error_apply(apply);
            }
            ErrorApplyPhase::Install => {
                let current_snapshot = self.snapshot.load_full();
                let policy_changed = !Arc::ptr_eq(&self.policy_revision, &apply.policy_revision);
                if policy_changed && (self.planning.is_some() || self.planning_commit.is_some()) {
                    apply.phase = ErrorApplyPhase::WaitingForPlanning;
                    return false;
                }
                if !Arc::ptr_eq(&self.desired, &apply.desired)
                    || !Arc::ptr_eq(&self.stale_origin_pins, &apply.stale_origin_pins)
                    || !Arc::ptr_eq(&current_snapshot, &apply.base_snapshot)
                    || !Arc::ptr_eq(&self.metadata, &apply.base_metadata)
                    || policy_changed
                {
                    self.rebase_error_apply(apply);
                    return false;
                }
                let transition = if apply.material_changed {
                    apply
                        .reserved_transition
                        .or_else(|| self.next_content_transition())
                } else {
                    None
                };
                if apply.material_changed && transition.is_none() {
                    apply.phase = ErrorApplyPhase::Complete;
                    return true;
                }
                self.metadata =
                    Arc::new(std::mem::replace(&mut apply.metadata, MetadataRoots::new()));
                self.rearm_retry_wait();
                if let Some((sequence, revisions)) = transition {
                    let candidate = apply
                        .candidate_snapshot
                        .take()
                        .expect("material ErrorApply candidate installs once")
                        .with_revisions(revisions);
                    let damage = std::mem::replace(&mut apply.damage, CompletionDamage::new());
                    self.finish_validated_publication(candidate, revisions, sequence, damage);
                } else if let Some(candidate) = apply.candidate_snapshot.take() {
                    // A masked error can be publicly identical while a
                    // higher-priority loading/settled claim remains. Retain
                    // the private claim so later removal promotes the exact
                    // attempt without manufacturing another loader result.
                    self.snapshot.store(candidate);
                }
                apply.phase = ErrorApplyPhase::Complete;
                return true;
            }
            ErrorApplyPhase::Complete => return true,
        }
        false
    }

    fn update_cache_diagnostics(&self) {
        self.diagnostics
            .current_accounted_bytes
            .store(self.cache.current_accounted_bytes(), Ordering::Relaxed);
        self.diagnostics.current_declared_payload_bytes.store(
            self.cache.current_declared_payload_bytes(),
            Ordering::Relaxed,
        );
        self.diagnostics.current_framework_structural_bytes.store(
            self.cache.current_framework_structural_bytes(),
            Ordering::Relaxed,
        );
        self.diagnostics
            .current_tiles
            .store(self.cache.len(), Ordering::Relaxed);
        #[cfg(feature = "test-introspection")]
        self.diagnostics
            .stale_reuse_origins
            .store(self.cache.reuse_origin_count(), Ordering::Relaxed);
        debug_assert_eq!(self.cache.reuse_origin_count(), self.cache.len());
        debug_assert_eq!(
            self.cache.current_accounted_bytes(),
            self.cache
                .current_declared_payload_bytes()
                .checked_add(self.cache.current_framework_structural_bytes())
                .expect("cache component byte accounting cannot overflow")
        );
    }

    fn note_policy_change(&mut self) {
        self.policy_revision = Arc::new(());
    }

    fn finish_validated_publication(
        &mut self,
        next_snapshot: Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>,
        revisions: DataRevisions,
        next_sequence: u64,
        damage: CompletionDamage<ColumnKey>,
    ) {
        debug_assert!(
            next_snapshot.retained_declared_payload_bytes() <= self.cache.current_accounted_bytes(),
            "active snapshot payload bytes must remain covered by cache accounting"
        );
        self.snapshot.store(next_snapshot);
        self.revisions = revisions;
        self.change_sequence = next_sequence;
        let kind = if damage.detailed {
            DataChangeKind::Cells {
                rows: damage.rows,
                columns: ChangedColumns::Keys(damage.columns),
            }
        } else {
            DataChangeKind::Reset
        };
        self.changes
            .publish_unlocked(TableChangeSet::Data(DataChangeSet {
                sequence: next_sequence,
                revisions,
                kind,
            }));
    }
}

async fn wait_for_retry(wait: &mut Option<RetryWaitFuture>) -> (Instant, u64) {
    match wait {
        Some(wait) => wait.await,
        None => std::future::pending().await,
    }
}

fn append_pending_batch<ColumnKey: TableKey>(
    batches: &mut VecDeque<Vec<PlannedRequest<ColumnKey>>>,
    request: PlannedRequest<ColumnKey>,
    max_batch_tiles: usize,
) {
    let append = batches
        .back()
        .is_some_and(|batch| can_append_request(batch, &request, max_batch_tiles));
    if append {
        batches
            .back_mut()
            .expect("append requires one pending batch")
            .push(request);
    } else {
        batches.push_back(vec![request]);
    }
}

fn can_append_request<ColumnKey: TableKey>(
    batch: &[PlannedRequest<ColumnKey>],
    request: &PlannedRequest<ColumnKey>,
    max_batch_tiles: usize,
) -> bool {
    let Some(last) = batch.last() else {
        return true;
    };
    let left = last.key.coordinate;
    let right = request.key.coordinate;
    let adjacent = (left.row_tile == right.row_tile
        && left.column_tile.checked_add(1) == Some(right.column_tile))
        || (left.column_tile == right.column_tile
            && left.row_tile.checked_add(1) == Some(right.row_tile));
    batch.len() < max_batch_tiles
        && last.key.data_generation == request.key.data_generation
        && last.priority == request.priority
        && adjacent
}

fn retry_backoff(
    initial: Duration,
    maximum: Duration,
    retry_number: u32,
    jitter_sample: f64,
) -> Duration {
    let mut cap = initial.min(maximum);
    for _ in 0..retry_number.saturating_sub(1).min(128) {
        if cap >= maximum {
            break;
        }
        cap = cap.saturating_mul(2).min(maximum);
    }
    let unit = if jitter_sample.is_finite() {
        jitter_sample.clamp(0.0, 1.0)
    } else {
        0.0
    };
    cap.mul_f64(unit)
}

#[cfg(test)]
mod tests {
    use super::retry_backoff;
    use std::time::Duration;

    #[test]
    fn retry_backoff_reaches_configured_cap_beyond_thirty_two_attempts() {
        assert_eq!(
            retry_backoff(Duration::from_nanos(1), Duration::from_secs(3), 33, 1.0,),
            Duration::from_secs(3)
        );
    }
}
