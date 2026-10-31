//! In-memory table sources. `data` holds the row source and `columns` the
//! column source; this module keeps the vocabulary both share.

use std::cmp::Ordering as CmpOrdering;
use std::num::NonZeroU64;
use std::sync::Arc;
#[cfg(feature = "test-introspection")]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kui::composites::TableIndex;
use rustc_hash::FxHashMap;
#[cfg(feature = "test-introspection")]
use tokio::sync::Notify;
#[cfg(feature = "test-introspection")]
use tokio_util::sync::CancellationToken;

use super::{ColumnMetricDamage, IntentReceipt, IntentToken, TableDataError, TableKey};

mod columns;
mod data;
mod query;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "tables TB2 Task 16 reads snapshots through the store"
    )
)]
mod storage;
mod worker;

pub use columns::{InMemoryColumnSnapshot, InMemoryTableColumnControls, InMemoryTableColumnSource};
pub use data::{InMemoryDataSnapshot, InMemoryTableControls, InMemoryTableDataSource};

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
