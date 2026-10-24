mod cache;
#[cfg(feature = "bench-internals")]
mod completion_gate;
mod diagnostics;
mod persistent;
mod request;
mod snapshot;
mod worker;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use kui::composites::TableIndex;
use kui::lifecycle::RuntimeContext;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    ChangeBroadcaster, ChangedColumns, DataChangeKind, DataChangeSet, DataRevisions,
    DemandPriority, IntentCompletion, IntentReceipt, IntentToken, SortRequest, TableChangeListener,
    TableChangeSet, TableDataBinding, TableDataError, TableDataSnapshot, TableDataSource,
    TableDemandLease, TableDemandReceiver, TableDemandRetentionPolicy, TableErrorKind, TableKey,
    TableLoadState, TableRetryRequest, TableViewportDemand, table_demand_channel,
};

#[cfg(feature = "bench-internals")]
pub use completion_gate::TileCompletionGate;
use diagnostics::AtomicTiledSourceDiagnostics;
pub use diagnostics::TiledSourceDiagnostics;
pub use request::*;
use snapshot::TiledSnapshot;
use worker::{DemandUpdate, Worker, WorkerCommand, WorkerDependencies};

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
struct PreparedCompletionReservation {
    reserved: Arc<AtomicBool>,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
impl Drop for PreparedCompletionReservation {
    fn drop(&mut self) {
        self.reserved.store(false, Ordering::Release);
    }
}

/// Opaque orchestration handle for one real tiled-loader completion.
///
/// This type exists only for tests and internal benchmarks. It carries no
/// tile payload and has no publication path of its own: after
/// [`Self::wait_until_prepared`] observes the worker paused immediately before
/// completion validation, [`Self::publish_prepared_completion`] only releases
/// that pause. The worker then executes its unchanged production validation,
/// cache, snapshot, accounting, and change-delivery state machine.
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[must_use = "dropping the handle releases the paused production completion"]
pub struct PreparedTileCompletion {
    entered: Option<tokio::sync::oneshot::Receiver<()>>,
    release: Option<tokio::sync::oneshot::Sender<()>>,
    completed: Option<tokio::sync::oneshot::Receiver<()>>,
    reservation: Option<PreparedCompletionReservation>,
    prepared: bool,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
impl PreparedTileCompletion {
    fn release_prepared_completion(&mut self) -> Result<(), TableDataError> {
        if !self.prepared {
            return Err(TableDataError::invalid(
                "prepared tiled completion must be observed before release",
            ));
        }
        self.release
            .take()
            .expect("prepared completion release is consumed once")
            .send(())
            .map_err(|_| TableDataError::invalid("prepared tiled completion worker is closed"))
    }

    /// Wait until the real worker completion reaches `PrepareValidation`.
    pub async fn wait_until_prepared(&mut self) -> Result<(), TableDataError> {
        let entered = self.entered.take().ok_or_else(|| {
            TableDataError::invalid("prepared tiled completion was already observed")
        })?;
        match entered.await {
            Ok(()) => {
                self.prepared = true;
                Ok(())
            }
            Err(_) => {
                self.release.take();
                self.reservation.take();
                Err(TableDataError::invalid(
                    "prepared tiled completion was cancelled before validation",
                ))
            }
        }
    }

    /// Release the gate into the unchanged production completion transaction.
    ///
    /// No tile data is accepted here and this method cannot directly publish a
    /// snapshot or change notification.
    pub fn publish_prepared_completion(mut self) -> Result<(), TableDataError> {
        self.release_prepared_completion()
    }

    /// Release the prepared completion and await the worker's completed
    /// production transaction without polling diagnostic counters.
    pub async fn publish_prepared_completion_and_wait(mut self) -> Result<(), TableDataError> {
        let completed = self.completed.take().ok_or_else(|| {
            TableDataError::invalid("prepared tiled completion signal was already consumed")
        })?;
        self.release_prepared_completion()?;
        completed.await.map_err(|_| {
            TableDataError::invalid("prepared tiled completion ended before publication")
        })
    }
}

#[cfg(feature = "test-introspection")]
pub fn tile_memory_accounting_for_test(
    rows: usize,
    columns: usize,
    declared_payload_bytes: usize,
) -> Result<(usize, usize, usize), TableDataError> {
    let accounting = snapshot::tile_memory_accounting(rows, columns, declared_payload_bytes)?;
    Ok((
        accounting.declared_payload_bytes,
        accounting.framework_structural_bytes,
        accounting.accounted_bytes,
    ))
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TileShape {
    pub rows: u32,
    pub columns: u32,
}

impl TileShape {
    pub fn new(rows: u32, columns: u32) -> Result<Self, TableDataError> {
        if rows == 0 || columns == 0 {
            return Err(TableDataError::invalid(
                "tile row and column dimensions must be nonzero",
            ));
        }
        Ok(Self { rows, columns })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TileCoordinate {
    pub row_tile: u64,
    pub column_tile: u64,
}

impl TileCoordinate {
    #[must_use]
    pub const fn new(row_tile: u64, column_tile: u64) -> Self {
        Self {
            row_tile,
            column_tile,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TiledSourceConfig {
    pub shape: TileShape,
    /// Hard quota for the current cache's accounted bytes: loader-declared
    /// payload retention plus framework-authorized resolved-index storage.
    ///
    /// This is not allocator RSS and does not include generic map/key heap or
    /// payload Arcs retained only by older immutable snapshots.
    pub max_accounted_bytes: usize,
    pub max_tiles: usize,
    pub max_in_flight: usize,
    pub max_queued: usize,
    pub max_batch_tiles: usize,
    pub max_work_units_per_turn: usize,
    /// Maximum selector entries retained by one demand or retry intent.
    /// Demand entries are projected stable columns; retry entries are row
    /// ranges plus explicit stable-column keys. This is input-memory
    /// authorization, not a logical row or column dimension limit.
    pub max_selector_units_per_intent: usize,
    pub max_retries: u32,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

#[cfg(feature = "test-introspection")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TiledWorkerMetadataForTest {
    pub live_leases: usize,
    pub desired_tiles: usize,
    pub stale_origin_pins: usize,
    pub latest_attempts: usize,
    pub active_batches: usize,
    pub active_batch_members: usize,
    pub queued_batches: usize,
    pub queued_tiles: usize,
    pub retry_counts: usize,
    pub scheduled_retries: usize,
    pub scheduled_retry_deadlines: usize,
    pub live_retry_waits: usize,
    pub manual_retry_keys: usize,
    pub failed_keys: usize,
}

impl Default for TiledSourceConfig {
    fn default() -> Self {
        Self {
            shape: TileShape {
                rows: 128,
                columns: 16,
            },
            max_accounted_bytes: 64 * 1024 * 1024,
            max_tiles: 4_096,
            max_in_flight: 8,
            max_queued: 256,
            max_batch_tiles: 8,
            max_work_units_per_turn: 4_096,
            max_selector_units_per_intent: 4_096,
            max_retries: 4,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(5),
        }
    }
}

impl TiledSourceConfig {
    fn validate(&self) -> Result<(), TableDataError> {
        for (name, value) in [
            ("max_accounted_bytes", self.max_accounted_bytes),
            ("max_tiles", self.max_tiles),
            ("max_in_flight", self.max_in_flight),
            ("max_queued", self.max_queued),
            ("max_batch_tiles", self.max_batch_tiles),
            ("max_work_units_per_turn", self.max_work_units_per_turn),
            (
                "max_selector_units_per_intent",
                self.max_selector_units_per_intent,
            ),
        ] {
            if value == 0 {
                return Err(TableDataError::invalid(format!(
                    "tiled source {name} must be nonzero"
                )));
            }
        }
        if self.shape.rows == 0 || self.shape.columns == 0 {
            return Err(TableDataError::invalid(
                "tile row and column dimensions must be nonzero",
            ));
        }
        snapshot::tile_memory_accounting(self.shape.rows as usize, self.shape.columns as usize, 1)?;
        if self.initial_backoff > self.max_backoff {
            return Err(TableDataError::invalid(
                "initial retry backoff must not exceed maximum backoff",
            ));
        }
        for (name, value) in [
            ("max_in_flight", self.max_in_flight),
            ("max_queued", self.max_queued),
        ] {
            if value > tokio::sync::Semaphore::MAX_PERMITS {
                return Err(TableDataError::invalid(format!(
                    "tiled source {name} exceeds the Tokio semaphore capacity"
                )));
            }
        }
        self.max_queued
            .checked_mul(self.max_batch_tiles)
            .ok_or_else(|| {
                TableDataError::invalid("tiled source queued-tile authorization overflows usize")
            })?;
        self.max_queued
            .checked_mul(self.max_selector_units_per_intent)
            .and_then(|one_intent_kind| one_intent_kind.checked_mul(2))
            .ok_or_else(|| {
                TableDataError::invalid(
                    "tiled source retained demand-plus-retry selector authorization overflows usize",
                )
            })?;
        self.max_queued.checked_mul(24).ok_or_else(|| {
            TableDataError::invalid("tiled source budget point-index bound overflows usize")
        })?;
        self.max_queued
            .checked_mul(usize::BITS as usize)
            .and_then(|bound| bound.checked_mul(6))
            .ok_or_else(|| {
                TableDataError::invalid(
                    "tiled source budget interval-index membership bound overflows usize",
                )
            })?;
        let desired = self.max_desired_tiles()?;
        let claims_per_tile = (self.shape.columns as usize)
            .checked_add(1)
            .ok_or_else(|| {
                TableDataError::invalid(
                    "tiled source per-tile active-claim authorization overflows usize",
                )
            })?;
        desired.checked_mul(claims_per_tile).ok_or_else(|| {
            TableDataError::invalid(
                "tiled source projected-plus-row claim authorization overflows usize",
            )
        })?;
        Ok(())
    }

    fn max_desired_tiles(&self) -> Result<usize, TableDataError> {
        self.max_in_flight
            .checked_mul(self.max_batch_tiles)
            .and_then(|in_flight| {
                self.max_queued
                    .checked_mul(self.max_batch_tiles)
                    .and_then(|queued| in_flight.checked_add(queued))
            })
            .and_then(|outstanding| outstanding.checked_add(self.max_tiles))
            .ok_or_else(|| {
                TableDataError::invalid("tiled source desired-tile authorization overflows usize")
            })
    }
}

pub struct TiledTableDataSource<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    inner: Arc<SourceInner<CellInput, RowKey, ColumnKey>>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Clone
    for TiledTableDataSource<CellInput, RowKey, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct SourceInner<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    runtime: RuntimeContext,
    snapshot: Arc<ArcSwap<TiledSnapshot<CellInput, RowKey, ColumnKey>>>,
    changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    commands: mpsc::Sender<WorkerCommand<CellInput, RowKey, ColumnKey>>,
    diagnostics: Arc<AtomicTiledSourceDiagnostics>,
    config: Arc<TiledSourceConfig>,
    source_cancel: CancellationToken,
    terminal: Arc<AtomicBool>,
    next_lease_id: AtomicU64,
    active_relays: Arc<AtomicUsize>,
    active_retry_intents: Arc<AtomicUsize>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    prepared_completion_reserved: Arc<AtomicBool>,
    #[cfg(feature = "bench-internals")]
    tile_completion_gate: TileCompletionGate,
}

pub(super) struct AdmittedRetry<ColumnKey> {
    pub(super) request: TableRetryRequest<ColumnKey>,
    pub(super) admission: RetryAdmissionGuard,
}

pub(super) struct RetryAdmissionGuard {
    active_retry_intents: Arc<AtomicUsize>,
}

impl Drop for RetryAdmissionGuard {
    fn drop(&mut self) {
        let previous = self.active_retry_intents.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "retry admission counter underflow");
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Drop
    for SourceInner<CellInput, RowKey, ColumnKey>
{
    fn drop(&mut self) {
        self.source_cancel.cancel();
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    TiledTableDataSource<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    // Keep runtime, loader, clock, jitter, and resource policy explicit so
    // construction exposes every dependency that controls deterministic I/O.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        row_count: TableIndex,
        initial_revisions: DataRevisions,
        initial_data_generation: u64,
        runtime: RuntimeContext,
        loader: Arc<dyn TableTileLoader<CellInput, RowKey, ColumnKey>>,
        clock: Arc<dyn TableClock>,
        jitter: Arc<dyn JitterSource>,
        config: TiledSourceConfig,
    ) -> Result<Self, TableDataError> {
        config.validate()?;
        if initial_revisions.content == u64::MAX {
            return Err(TableDataError::invalid(
                "tiled source initial content revision is exhausted",
            ));
        }
        if initial_data_generation == u64::MAX {
            return Err(TableDataError::invalid(
                "tiled source initial data generation is exhausted",
            ));
        }
        let config = Arc::new(config);
        let diagnostics = Arc::new(AtomicTiledSourceDiagnostics::default());
        let source_cancel = CancellationToken::new();
        let terminal = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(ArcSwap::from(TiledSnapshot::empty(
            row_count,
            initial_revisions,
            initial_data_generation,
            config.shape,
        )));
        let changes = ChangeBroadcaster::default();
        let (commands, receiver) = mpsc::channel(config.max_queued);
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        let prepared_completion_reserved = Arc::new(AtomicBool::new(false));
        #[cfg(feature = "bench-internals")]
        let (tile_completion_gate, worker_completion_gate) = completion_gate::completion_gate();
        let worker = Worker::new(WorkerDependencies {
            row_count,
            data_generation: initial_data_generation,
            config: Arc::clone(&config),
            runtime: runtime.clone(),
            loader,
            clock,
            jitter,
            command_tx: commands.clone(),
            command_rx: receiver,
            diagnostics: Arc::clone(&diagnostics),
            source_cancel: source_cancel.clone(),
            terminal: Arc::clone(&terminal),
            snapshot: Arc::clone(&snapshot),
            changes: changes.clone(),
            revisions: initial_revisions,
            #[cfg(feature = "bench-internals")]
            tile_completion_gate: worker_completion_gate,
        });
        runtime.spawn_supervised("kui-table-tiled-worker", move |runtime_cancel| async move {
            worker.run(runtime_cancel).await
        });
        Ok(Self {
            inner: Arc::new(SourceInner {
                runtime,
                snapshot,
                changes,
                commands,
                diagnostics,
                config,
                source_cancel,
                terminal,
                next_lease_id: AtomicU64::new(1),
                active_relays: Arc::new(AtomicUsize::new(0)),
                active_retry_intents: Arc::new(AtomicUsize::new(0)),
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                prepared_completion_reserved,
                #[cfg(feature = "bench-internals")]
                tile_completion_gate,
            }),
        })
    }

    #[must_use]
    pub fn diagnostics(&self) -> TiledSourceDiagnostics {
        self.inner.diagnostics.snapshot()
    }

    #[must_use]
    pub fn config(&self) -> &TiledSourceConfig {
        &self.inner.config
    }

    #[must_use]
    /// Return the current-cache accounted-byte quota.
    ///
    /// See [`TiledSourceConfig::max_accounted_bytes`]; this is not a process
    /// RSS or total historical-snapshot memory limit.
    pub fn max_accounted_bytes(&self) -> usize {
        self.inner.config.max_accounted_bytes
    }

    #[must_use]
    pub fn max_tiles(&self) -> usize {
        self.inner.config.max_tiles
    }

    #[must_use]
    pub fn max_in_flight(&self) -> usize {
        self.inner.config.max_in_flight
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn active_demand_relays_for_test(&self) -> usize {
        self.inner.active_relays.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-introspection")]
    pub fn set_next_lease_id_for_test(&self, next: u64) {
        self.inner.next_lease_id.store(next, Ordering::Relaxed);
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn next_lease_id_for_test(&self) -> u64 {
        self.inner.next_lease_id.load(Ordering::Relaxed)
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn lookup_probe_count_for_test(&self) -> u64 {
        self.inner.snapshot.load().lookup_probe_count_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn budget_error_region_count_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .budget_error_region_count_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn transient_error_entry_count_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .transient_error_entry_count_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn active_cell_bucket_count_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .active_cell_bucket_count_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn active_claim_count_for_test(&self) -> usize {
        self.inner.snapshot.load().active_claim_count_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn active_mutation_steps_for_test(&self) -> u64 {
        self.inner
            .diagnostics
            .active_mutation_steps
            .load(Ordering::Relaxed)
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn stale_reuse_probe_count_for_test(&self) -> u64 {
        self.inner
            .diagnostics
            .stale_reuse_probes
            .load(Ordering::Relaxed)
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn stale_reuse_index_origins_for_test(&self) -> usize {
        self.inner
            .diagnostics
            .stale_reuse_origins
            .load(Ordering::Relaxed)
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn blocked_relay_reserve_count_for_test(&self) -> u64 {
        self.inner
            .diagnostics
            .blocked_relay_reserves
            .load(Ordering::Relaxed)
    }

    /// Epoch of the latest viewport demand a relay forwarded into the worker
    /// mailbox, or zero before the first one.
    ///
    /// A demand lease is a latest-value slot, so a relay forwards only the
    /// newest demand and counts `mailbox_coalesces` when a newer epoch
    /// supersedes the one it woke for. A single-lease test compares this with
    /// the Table's published epoch to order its next publication after the
    /// relay instead of racing it. With several live leases this is whichever
    /// relay forwarded last.
    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn relayed_demand_epoch_for_test(&self) -> u64 {
        self.inner
            .diagnostics
            .relayed_demand_epoch
            .load(Ordering::Acquire)
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn completion_send_waiters_for_test(&self) -> usize {
        self.inner
            .diagnostics
            .completion_send_waiters
            .load(Ordering::Acquire)
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn planning_projection_visits_for_test(&self) -> u64 {
        self.inner
            .diagnostics
            .planning_projection_visits
            .load(Ordering::Relaxed)
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn worker_mailbox_capacity_for_test(&self) -> usize {
        self.inner.commands.capacity()
    }

    #[cfg(feature = "test-introspection")]
    pub async fn block_worker_for_test(
        &self,
    ) -> Result<tokio::sync::oneshot::Sender<()>, TableDataError> {
        let (entered, wait_until_entered) = tokio::sync::oneshot::channel();
        let (release, wait_until_released) = tokio::sync::oneshot::channel();
        self.inner
            .commands
            .send(WorkerCommand::BlockForTest {
                entered,
                release: wait_until_released,
            })
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker is closed"))?;
        wait_until_entered
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker barrier was cancelled"))?;
        Ok(release)
    }

    /// Arm a one-shot pause for the next real loader completion.
    ///
    /// The gate is installed before the loader is allowed to respond, then
    /// [`PreparedTileCompletion::wait_until_prepared`] deterministically
    /// observes the worker at `PrepareValidation`, before the loader result is
    /// taken. Only one completion gate may be armed at a time.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub async fn prepare_next_tile_completion(
        &self,
    ) -> Result<PreparedTileCompletion, TableDataError> {
        self.inner
            .prepared_completion_reserved
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                TableDataError::would_block("a prepared tiled completion gate is already reserved")
            })?;
        let reservation = PreparedCompletionReservation {
            reserved: Arc::clone(&self.inner.prepared_completion_reserved),
        };
        let (entered, wait_until_entered) = tokio::sync::oneshot::channel();
        let (release, wait_until_released) = tokio::sync::oneshot::channel();
        let (completed, wait_until_completed) = tokio::sync::oneshot::channel();
        let (installed, wait_until_installed) = tokio::sync::oneshot::channel();
        self.inner
            .commands
            .send(WorkerCommand::InstallPreparedCompletionGate {
                entered,
                release: wait_until_released,
                completed,
                installed,
            })
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker is closed"))?;
        if !wait_until_installed.await.map_err(|_| {
            TableDataError::invalid("prepared tiled completion gate installation was cancelled")
        })? {
            return Err(TableDataError::would_block(
                "a prepared tiled completion gate is already armed",
            ));
        }
        Ok(PreparedTileCompletion {
            entered: Some(wait_until_entered),
            release: Some(release),
            completed: Some(wait_until_completed),
            reservation: Some(reservation),
            prepared: false,
        })
    }

    /// The source's reusable completion gate, allocated once with the source.
    #[cfg(feature = "bench-internals")]
    #[must_use]
    pub fn tile_completion_gate(&self) -> TileCompletionGate {
        self.inner.tile_completion_gate.clone()
    }

    #[cfg(feature = "test-introspection")]
    pub async fn install_active_mutation_barrier_for_test(
        &self,
        after_steps: u64,
    ) -> Result<
        (
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        ),
        TableDataError,
    > {
        let (entered, wait_until_entered) = tokio::sync::oneshot::channel();
        let (release, wait_until_released) = tokio::sync::oneshot::channel();
        let (armed, wait_until_armed) = tokio::sync::oneshot::channel();
        self.inner
            .commands
            .send(WorkerCommand::InstallActiveMutationBarrierForTest {
                after_steps,
                entered,
                release: wait_until_released,
                armed,
            })
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker is closed"))?;
        wait_until_armed.await.map_err(|_| {
            TableDataError::invalid("tiled source active-mutation barrier was cancelled")
        })?;
        Ok((wait_until_entered, release))
    }

    #[cfg(feature = "test-introspection")]
    pub async fn set_next_attempt_for_test(&self, next: Option<u64>) -> Result<(), TableDataError> {
        let (done, wait_until_done) = tokio::sync::oneshot::channel();
        self.inner
            .commands
            .send(WorkerCommand::SetNextAttemptForTest { next, done })
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker is closed"))?;
        wait_until_done
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker attempt hook cancelled"))
    }

    #[cfg(feature = "test-introspection")]
    pub async fn worker_metadata_for_test(
        &self,
    ) -> Result<TiledWorkerMetadataForTest, TableDataError> {
        let (respond, response) = tokio::sync::oneshot::channel();
        self.inner
            .commands
            .send(WorkerCommand::InspectForTest { respond })
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker is closed"))?;
        response
            .await
            .map_err(|_| TableDataError::invalid("tiled source worker inspection cancelled"))
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn secondary_index_entries_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .secondary_index_entries_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn resolved_selector_slots_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .resolved_selector_slots_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn resolved_owner_entries_for_test(&self) -> usize {
        self.inner.snapshot.load().resolved_owner_entries_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn resolved_structural_bytes_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .resolved_structural_bytes_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn cached_projected_columns_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .cached_projected_columns_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn retained_projection_keys_for_test(&self) -> usize {
        self.inner
            .snapshot
            .load()
            .retained_projection_keys_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn cached_row_blocks_for_test(&self) -> usize {
        self.inner.snapshot.load().cached_row_blocks_for_test()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn snapshot_retained_declared_payload_bytes_for_test(&self) -> usize {
        self.inner.snapshot.load().retained_declared_payload_bytes()
    }

    fn open_demand_relay(&self) -> TableDemandLease<ColumnKey> {
        let (lease, receiver) =
            table_demand_channel(TableDemandRetentionPolicy::ProjectionEntries {
                maximum: self.inner.config.max_selector_units_per_intent,
            });
        if self.inner.terminal.load(Ordering::Acquire) {
            lease.release();
            drop(receiver);
            return lease;
        }
        let lease_id = self.inner.next_lease_id.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |current| current.checked_add(1).filter(|next| *next != 0),
        );
        let Ok(lease_id) = lease_id else {
            self.inner
                .diagnostics
                .terminal_failures
                .fetch_add(1, Ordering::Relaxed);
            lease.release();
            drop(receiver);
            return lease;
        };
        if !try_admit_relay(&self.inner.active_relays, self.inner.config.max_queued) {
            self.inner
                .diagnostics
                .budget_rejections
                .fetch_add(1, Ordering::Relaxed);
            lease.release();
            drop(receiver);
            return lease;
        }
        let commands = self.inner.commands.clone();
        let source_cancel = self.inner.source_cancel.clone();
        let diagnostics = Arc::clone(&self.inner.diagnostics);
        let admission = RelayAdmissionGuard {
            active_relays: Arc::clone(&self.inner.active_relays),
        };
        let receiver = RelayReceiverOwner { receiver };
        self.inner.runtime.spawn_supervised(
            format!("kui-table-tiled-demand-{lease_id}"),
            move |runtime_cancel| async move {
                let _admission = admission;
                relay_demand(
                    lease_id,
                    receiver,
                    commands,
                    diagnostics,
                    source_cancel,
                    runtime_cancel,
                )
                .await
            },
        );
        lease
    }
}

fn try_admit_relay(active_relays: &AtomicUsize, limit: usize) -> bool {
    active_relays
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current < limit).then(|| current + 1)
        })
        .is_ok()
}

struct RelayAdmissionGuard {
    active_relays: Arc<AtomicUsize>,
}

struct RelayReceiverOwner<ColumnKey> {
    receiver: TableDemandReceiver<ColumnKey>,
}

impl<ColumnKey> Drop for RelayReceiverOwner<ColumnKey> {
    fn drop(&mut self) {
        self.receiver.close();
    }
}

impl Drop for RelayAdmissionGuard {
    fn drop(&mut self) {
        let previous = self.active_relays.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "relay admission counter underflow");
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> TableDataSource<CellInput, RowKey, ColumnKey>
    for TiledTableDataSource<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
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
        self.open_demand_relay()
    }

    fn request_sort(&self, request: SortRequest<ColumnKey>) -> IntentReceipt {
        reject_intent(
            request.token,
            "tiled source sorting requires a loader-specific coordinator",
        )
    }

    fn refresh(&self, token: IntentToken) -> IntentReceipt {
        if self.inner.terminal.load(Ordering::Acquire) {
            return IntentReceipt::Rejected {
                token,
                error: TableDataError::invalid("tiled source is in a terminal state"),
            };
        }
        let (settler, completion) = IntentCompletion::channel();
        match self
            .inner
            .commands
            .try_send(WorkerCommand::Refresh(settler))
        {
            Ok(()) => IntentReceipt::Accepted { token, completion },
            Err(mpsc::error::TrySendError::Full(_)) => IntentReceipt::Rejected {
                token,
                error: TableDataError::would_block("tiled source worker mailbox is full"),
            },
            Err(mpsc::error::TrySendError::Closed(_)) => IntentReceipt::Rejected {
                token,
                error: TableDataError::invalid("tiled source worker is closed"),
            },
        }
    }

    fn retry(&self, request: TableRetryRequest<ColumnKey>) -> IntentReceipt {
        let token = request.token;
        if self.inner.terminal.load(Ordering::Acquire) {
            return IntentReceipt::Rejected {
                token,
                error: TableDataError::invalid("tiled source is in a terminal state"),
            };
        }
        if request.data_generation != self.inner.snapshot.load().demand_generation() {
            return IntentReceipt::Rejected {
                token,
                error: TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "retry targets a stale tiled data generation",
                ),
            };
        }
        let column_units = match &request.columns {
            ChangedColumns::All => 0,
            ChangedColumns::Keys(keys) => keys.len(),
        };
        let selector_units = request.rows.len().checked_add(column_units);
        if selector_units
            .is_none_or(|units| units > self.inner.config.max_selector_units_per_intent)
        {
            return IntentReceipt::Rejected {
                token,
                error: TableDataError::new(
                    TableErrorKind::BudgetExceeded,
                    "retry selector exceeds configured worker-memory authorization",
                ),
            };
        }
        if !try_admit_relay(
            &self.inner.active_retry_intents,
            self.inner.config.max_queued,
        ) {
            return IntentReceipt::Rejected {
                token,
                error: TableDataError::would_block("tiled source retry work authorization is full"),
            };
        }
        let admitted = AdmittedRetry {
            request,
            admission: RetryAdmissionGuard {
                active_retry_intents: Arc::clone(&self.inner.active_retry_intents),
            },
        };
        let (settler, completion) = IntentCompletion::channel();
        match self
            .inner
            .commands
            .try_send(WorkerCommand::Retry(admitted, settler))
        {
            Ok(()) => IntentReceipt::Accepted { token, completion },
            Err(mpsc::error::TrySendError::Full(_)) => IntentReceipt::Rejected {
                token,
                error: TableDataError::would_block("tiled source worker mailbox is full"),
            },
            Err(mpsc::error::TrySendError::Closed(_)) => IntentReceipt::Rejected {
                token,
                error: TableDataError::invalid("tiled source worker is closed"),
            },
        }
    }
}

fn reject_intent(token: IntentToken, message: &'static str) -> IntentReceipt {
    IntentReceipt::Rejected {
        token,
        error: TableDataError::new(TableErrorKind::Permanent, message),
    }
}

async fn relay_demand<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    lease_id: u64,
    receiver: RelayReceiverOwner<ColumnKey>,
    commands: mpsc::Sender<WorkerCommand<CellInput, RowKey, ColumnKey>>,
    diagnostics: Arc<AtomicTiledSourceDiagnostics>,
    source_cancel: CancellationToken,
    runtime_cancel: CancellationToken,
) -> Result<(), String>
where
    CellInput: Send + Sync + 'static,
{
    let mut candidate = receiver.receiver.observe();
    let mut may_have_coalesced = false;
    loop {
        #[cfg(feature = "test-introspection")]
        if commands.capacity() == 0 {
            diagnostics
                .blocked_relay_reserves
                .fetch_add(1, Ordering::Relaxed);
        }
        let permit = tokio::select! {
            () = source_cancel.cancelled() => return Ok(()),
            () = runtime_cancel.cancelled() => return Ok(()),
            permit = commands.reserve() => permit.map_err(|_| "tiled worker command channel closed".to_owned())?,
        };
        let latest = receiver.receiver.observe();
        let candidate_demand = candidate.latest();
        let latest_demand = latest.latest();
        if may_have_coalesced
            && (candidate.is_released() != latest.is_released()
                || !same_optional_arc(candidate_demand.as_ref(), latest_demand.as_ref()))
        {
            diagnostics
                .mailbox_coalesces
                .fetch_add(1, Ordering::Relaxed);
        }
        let released = latest.is_released();
        #[cfg(feature = "test-introspection")]
        let relayed_epoch = latest_demand.as_ref().map(|demand| demand.epoch());
        permit.send(WorkerCommand::Demand(DemandUpdate {
            lease_id,
            demand: latest_demand,
            released,
        }));
        #[cfg(feature = "test-introspection")]
        if let Some(epoch) = relayed_epoch {
            // Release after the send: a reader that observes this epoch
            // orders its later mailbox sends after this demand.
            diagnostics
                .relayed_demand_epoch
                .store(epoch, Ordering::Release);
        }
        if released {
            return Ok(());
        }
        candidate = tokio::select! {
            () = source_cancel.cancelled() => return Ok(()),
            () = runtime_cancel.cancelled() => return Ok(()),
            changed = receiver.receiver.wait_for_change(&latest) => changed,
        };
        may_have_coalesced = true;
    }
}

fn same_optional_arc<T>(left: Option<&Arc<T>>, right: Option<&Arc<T>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_polled_relay_future_closes_its_captured_receiver() {
        let (lease, receiver) = table_demand_channel::<u64>(TableDemandRetentionPolicy::Unbounded);
        let owner = RelayReceiverOwner { receiver };
        let never_polled = async move {
            let _owner = owner;
            std::future::pending::<()>().await;
        };
        drop(never_polled);
        assert!(lease.suspend().is_err());
    }
}
