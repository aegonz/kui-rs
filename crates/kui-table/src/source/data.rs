use std::hash::Hash;
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::Arc;

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use std::sync::atomic::{AtomicU64, Ordering};

use kui::composites::TableIndex;
use rustc_hash::FxHashMap;

use super::change::ChangeBroadcaster;
use super::{
    DataRevisions, IntentReceipt, IntentToken, SortDescriptor, SortDirection, SortRequest,
    TableChangeListener, TableChangeSet, TableDataError, TableDemandLease, TableLoadState,
    TableRetryRequest, TableSourceBinding,
};

pub trait TableKey: Clone + core::fmt::Debug + Eq + Hash + Send + Sync + 'static {}

impl<T> TableKey for T where T: Clone + core::fmt::Debug + Eq + Hash + Send + Sync + 'static {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommittedPage {
    pub index: u64,
    pub size: u64,
    pub total_pages: Option<u64>,
}

pub struct CommittedSort<ColumnKey: TableKey> {
    descriptors: Arc<[SortDescriptor<ColumnKey>]>,
    by_column: Arc<FxHashMap<ColumnKey, SortDirection>>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    index_lookups: Arc<AtomicU64>,
}

impl<ColumnKey: TableKey> CommittedSort<ColumnKey> {
    pub fn new(descriptors: Arc<[SortDescriptor<ColumnKey>]>) -> Result<Self, TableDataError> {
        let mut by_column = FxHashMap::default();
        for descriptor in descriptors.iter() {
            if by_column
                .insert(descriptor.column.clone(), descriptor.direction)
                .is_some()
            {
                return Err(TableDataError::invalid(
                    "committed sort metadata contains a duplicate stable column key",
                ));
            }
        }
        Ok(Self {
            descriptors,
            by_column: Arc::new(by_column),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            index_lookups: Arc::new(AtomicU64::new(0)),
        })
    }

    #[must_use]
    pub fn direction_for(&self, column: &ColumnKey) -> Option<SortDirection> {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.index_lookups.fetch_add(1, Ordering::Relaxed);
        self.by_column.get(column).copied()
    }

    #[must_use]
    pub fn descriptors_arc(&self) -> Arc<[SortDescriptor<ColumnKey>]> {
        Arc::clone(&self.descriptors)
    }

    /// Cheap immutable-state identity used by retained frame inputs.
    #[must_use]
    pub fn same_state(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.descriptors, &other.descriptors)
            && Arc::ptr_eq(&self.by_column, &other.by_column)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn index_lookups(&self) -> u64 {
        self.index_lookups.load(Ordering::Relaxed)
    }
}

impl<ColumnKey: TableKey> Clone for CommittedSort<ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            descriptors: Arc::clone(&self.descriptors),
            by_column: Arc::clone(&self.by_column),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            index_lookups: Arc::clone(&self.index_lookups),
        }
    }
}

impl<ColumnKey: TableKey> Default for CommittedSort<ColumnKey> {
    fn default() -> Self {
        Self {
            descriptors: Arc::from([]),
            by_column: Arc::new(FxHashMap::default()),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            index_lookups: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl<ColumnKey: TableKey> std::fmt::Debug for CommittedSort<ColumnKey> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("CommittedSort")
            .field(&self.descriptors)
            .finish()
    }
}

impl<ColumnKey: TableKey> PartialEq for CommittedSort<ColumnKey> {
    fn eq(&self, other: &Self) -> bool {
        self.descriptors == other.descriptors
    }
}

impl<ColumnKey: TableKey> Eq for CommittedSort<ColumnKey> {}

impl<ColumnKey: TableKey> Deref for CommittedSort<ColumnKey> {
    type Target = [SortDescriptor<ColumnKey>];

    fn deref(&self) -> &Self::Target {
        &self.descriptors
    }
}

impl<ColumnKey: TableKey> AsRef<[SortDescriptor<ColumnKey>]> for CommittedSort<ColumnKey> {
    fn as_ref(&self) -> &[SortDescriptor<ColumnKey>] {
        &self.descriptors
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommittedDataState<ColumnKey: TableKey> {
    pub sort: CommittedSort<ColumnKey>,
    pub filter_revision: u64,
    pub page: Option<CommittedPage>,
}

impl<ColumnKey: TableKey> Default for CommittedDataState<ColumnKey> {
    fn default() -> Self {
        Self {
            sort: CommittedSort::default(),
            filter_revision: 0,
            page: None,
        }
    }
}

pub trait TableDataSnapshot<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>:
    Send + Sync
{
    fn revisions(&self) -> DataRevisions;
    fn demand_generation(&self) -> u64;
    fn row_count(&self) -> TableIndex;
    fn row_key(&self, row: TableIndex) -> TableLoadState<RowKey>;
    fn cell(
        &self,
        row: TableIndex,
        display_column: TableIndex,
        column: &ColumnKey,
    ) -> TableLoadState<&CellInput>;
    fn committed_state(&self) -> &CommittedDataState<ColumnKey>;
}

pub type TableDataBinding<CellInput, RowKey, ColumnKey> =
    TableSourceBinding<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>;

pub trait TableDataSource<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey>:
    Send + Sync
{
    fn snapshot(&self) -> Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>;
    /// Capture the current immutable snapshot and install a live listener as
    /// one atomic source binding. A racing publication cannot be absent from
    /// both results, though it may appear in both.
    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableDataBinding<CellInput, RowKey, ColumnKey>, TableDataError>;
    fn open_demand(&self) -> TableDemandLease<ColumnKey>;
    fn request_sort(&self, request: SortRequest<ColumnKey>) -> IntentReceipt;
    fn refresh(&self, token: IntentToken) -> IntentReceipt;
    fn retry(&self, request: TableRetryRequest<ColumnKey>) -> IntentReceipt;
}

pub struct SyntheticTableDataSource<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    snapshot: Arc<SyntheticTableDataSnapshot<CellInput, RowKey, ColumnKey>>,
    changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    #[cfg(test)]
    demand_retention_policy: super::TableDemandRetentionPolicy,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Clone
    for SyntheticTableDataSource<CellInput, RowKey, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            snapshot: Arc::clone(&self.snapshot),
            changes: self.changes.clone(),
            #[cfg(test)]
            demand_retention_policy: self.demand_retention_policy,
        }
    }
}

pub struct SyntheticTableDataSnapshot<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    count: TableIndex,
    shared_input: CellInput,
    row_key: Arc<dyn Fn(TableIndex) -> RowKey + Send + Sync>,
    committed: CommittedDataState<ColumnKey>,
    marker: PhantomData<ColumnKey>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    SyntheticTableDataSource<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    pub fn new(
        count: TableIndex,
        shared_cell_input: CellInput,
        row_key: impl Fn(TableIndex) -> RowKey + Send + Sync + 'static,
    ) -> Self {
        Self {
            snapshot: Arc::new(SyntheticTableDataSnapshot {
                count,
                shared_input: shared_cell_input,
                row_key: Arc::new(row_key),
                committed: CommittedDataState::default(),
                marker: PhantomData,
            }),
            changes: ChangeBroadcaster::default(),
            #[cfg(test)]
            demand_retention_policy: super::TableDemandRetentionPolicy::Discard,
        }
    }

    #[cfg(test)]
    pub(crate) fn retain_demand_for_test(mut self) -> Self {
        self.demand_retention_policy = super::TableDemandRetentionPolicy::Unbounded;
        self
    }

    pub fn snapshot(&self) -> Arc<SyntheticTableDataSnapshot<CellInput, RowKey, ColumnKey>> {
        Arc::clone(&self.snapshot)
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    SyntheticTableDataSnapshot<CellInput, RowKey, ColumnKey>
{
    #[cfg(feature = "test-introspection")]
    pub const fn storage_units(&self) -> usize {
        1
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    TableDataSnapshot<CellInput, RowKey, ColumnKey>
    for SyntheticTableDataSnapshot<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    fn revisions(&self) -> DataRevisions {
        DataRevisions::default()
    }

    fn demand_generation(&self) -> u64 {
        0
    }

    fn row_count(&self) -> TableIndex {
        self.count
    }

    fn row_key(&self, row: TableIndex) -> TableLoadState<RowKey> {
        if row < self.count {
            TableLoadState::Ready((self.row_key)(row))
        } else {
            TableLoadState::Empty
        }
    }

    fn cell(
        &self,
        row: TableIndex,
        _display_column: TableIndex,
        _column: &ColumnKey,
    ) -> TableLoadState<&CellInput> {
        if row < self.count {
            TableLoadState::Ready(&self.shared_input)
        } else {
            TableLoadState::Empty
        }
    }

    fn committed_state(&self) -> &CommittedDataState<ColumnKey> {
        &self.committed
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> TableDataSource<CellInput, RowKey, ColumnKey>
    for SyntheticTableDataSource<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    fn snapshot(&self) -> Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>> {
        self.snapshot.clone()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableDataBinding<CellInput, RowKey, ColumnKey>, TableDataError> {
        self.changes.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>> =
                self.snapshot.clone();
            snapshot
        })
    }

    fn open_demand(&self) -> TableDemandLease<ColumnKey> {
        #[cfg(test)]
        let retention_policy = self.demand_retention_policy;
        #[cfg(not(test))]
        let retention_policy = super::TableDemandRetentionPolicy::Discard;
        let (lease, receiver) = super::table_demand_channel(retention_policy);
        drop(receiver);
        lease
    }

    fn request_sort(&self, request: SortRequest<ColumnKey>) -> IntentReceipt {
        unsupported(request.token)
    }

    fn refresh(&self, token: IntentToken) -> IntentReceipt {
        IntentReceipt::Accepted { token }
    }

    fn retry(&self, request: TableRetryRequest<ColumnKey>) -> IntentReceipt {
        IntentReceipt::Accepted {
            token: request.token,
        }
    }
}

fn unsupported(token: IntentToken) -> IntentReceipt {
    IntentReceipt::Rejected {
        token,
        error: TableDataError::invalid("synthetic source is immutable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{SortDescriptor, SortDirection};

    #[test]
    fn huge_committed_sort_metadata_resolves_one_key_with_one_index_lookup() {
        let descriptors: Arc<[SortDescriptor<u64>]> = (0..100_000)
            .map(|column| SortDescriptor {
                column,
                direction: if column == 99_999 {
                    SortDirection::Descending
                } else {
                    SortDirection::Ascending
                },
            })
            .collect::<Vec<_>>()
            .into();
        let committed = CommittedSort::new(descriptors).expect("stable sort keys are unique");

        assert_eq!(
            committed.direction_for(&99_999),
            Some(SortDirection::Descending)
        );
        assert_eq!(committed.index_lookups(), 1);
    }
}
