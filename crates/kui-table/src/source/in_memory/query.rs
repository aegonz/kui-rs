//! The in-memory data source's pure query model: what a query is, how two
//! queries differ, and how a computed display becomes the next snapshot's
//! state. Nothing here locks, publishes or settles an intent.

use std::cmp::Ordering as CmpOrdering;
use std::sync::Arc;

use kui::composites::{AxisRange, TableIndex};
use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::source::{
    CommittedDataState, CommittedPage, CommittedSort, DataChangeKind, DataRevisions,
    SortDescriptor, SortDirection, TableDataError, TableKey,
};

use super::data::InMemoryDataSnapshot;
use super::storage::RowStore;
use super::{InMemoryComparator, InMemoryFilter, PageRequest, checked_next, table_index_len};

/// One query: sort keys, an optional filter and an optional page.
pub(super) struct QueryConfig<CellInput, ColumnKey> {
    pub(super) sort: Arc<[SortDescriptor<ColumnKey>]>,
    pub(super) filter: Option<InMemoryFilter<CellInput>>,
    pub(super) page: Option<PageRequest>,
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

impl<CellInput, ColumnKey: TableKey> QueryConfig<CellInput, ColumnKey> {
    /// Which parts differ from `next`. A filter compares by `Arc` identity:
    /// a new predicate is a new filter even when it keeps the same rows.
    pub(super) fn delta(&self, next: &Self) -> QueryDelta {
        QueryDelta {
            sort: self.sort.as_ref() != next.sort.as_ref(),
            filter: !same_filter(self.filter.as_ref(), next.filter.as_ref()),
            page: !same_page_request(self.page, next.page),
        }
    }
}

/// The parts of a query that changed between two snapshots.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct QueryDelta {
    pub(super) sort: bool,
    pub(super) filter: bool,
    pub(super) page: bool,
}

impl QueryDelta {
    pub(super) const fn any(self) -> bool {
        self.sort || self.filter || self.page
    }
}

fn same_filter<CellInput>(
    left: Option<&InMemoryFilter<CellInput>>,
    right: Option<&InMemoryFilter<CellInput>>,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

fn same_page_request(left: Option<PageRequest>, right: Option<PageRequest>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.index == right.index && left.size == right.size,
        _ => false,
    }
}

/// Admission check: every sort column has a registered comparator and
/// appears once. Comparators are never unregistered, so a query that passes
/// here still resolves when the worker captures it.
pub(super) fn validate_query<CellInput, ColumnKey: TableKey>(
    query: &QueryConfig<CellInput, ColumnKey>,
    registry: &RwLock<FxHashMap<ColumnKey, InMemoryComparator<CellInput>>>,
) -> Result<(), TableDataError> {
    let registry = registry.read();
    for (index, descriptor) in query.sort.iter().enumerate() {
        if !registry.contains_key(&descriptor.column) {
            return Err(TableDataError::invalid(
                "sort references a column without a comparator",
            ));
        }
        if query.sort[..index]
            .iter()
            .any(|earlier| earlier.column == descriptor.column)
        {
            return Err(TableDataError::invalid(
                "committed sort metadata contains a duplicate stable column key",
            ));
        }
    }
    Ok(())
}

pub(super) fn comparators_for<CellInput, ColumnKey: TableKey>(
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

/// A computed query over one row store: the paged display and the full
/// filtered, sorted order it was cut from.
pub(super) struct ComputedDisplay {
    display: Vec<usize>,
    pre_page: Vec<usize>,
}

impl ComputedDisplay {
    fn pre_page_count(&self) -> usize {
        self.pre_page.len()
    }
}

/// `left` against `right` under `config`'s sort keys (`Equal` when there are
/// none). A tie keeps storage order: the sort below is stable.
pub(super) fn compare_rows<CellInput, ColumnKey: TableKey>(
    config: &QueryConfig<CellInput, ColumnKey>,
    comparators: &FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
    left: &CellInput,
    right: &CellInput,
) -> CmpOrdering {
    for descriptor in config.sort.iter() {
        let Some(comparator) = comparators.get(&descriptor.column) else {
            continue;
        };
        let ordering = comparator(left, right);
        let ordering = match descriptor.direction {
            SortDirection::Ascending => ordering,
            SortDirection::Descending => ordering.reverse(),
        };
        if !ordering.is_eq() {
            return ordering;
        }
    }
    CmpOrdering::Equal
}

pub(super) fn compute_display_for<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    rows: &RowStore<CellInput, RowKey>,
    config: &QueryConfig<CellInput, ColumnKey>,
    comparators: &FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
) -> ComputedDisplay
where
    CellInput: Send + Sync + 'static,
{
    // One walk of the trie into a flat array, so the sort compares plain
    // references instead of walking the trie on every comparison.
    let mut live: Vec<(usize, &CellInput)> = rows
        .live_rows()
        .filter(|&(_, _, value)| config.filter.as_ref().is_none_or(|filter| filter(value)))
        .map(|(storage, _, value)| (storage, value))
        .collect();
    if !config.sort.is_empty() {
        live.sort_by(|(_, left), (_, right)| compare_rows(config, comparators, left, right));
    }
    let mut display: Vec<usize> = live.into_iter().map(|(storage, _)| storage).collect();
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

/// The committed metadata after `next` replaces the old query.
fn committed_after<CellInput, ColumnKey: TableKey>(
    old: &CommittedDataState<ColumnKey>,
    next: &QueryConfig<CellInput, ColumnKey>,
    delta: QueryDelta,
    pre_page_count: usize,
) -> Result<CommittedDataState<ColumnKey>, TableDataError> {
    let mut committed = old.clone();
    if delta.sort {
        committed.sort = CommittedSort::new(Arc::clone(&next.sort))?;
    }
    if delta.filter {
        committed.filter_revision =
            checked_next(committed.filter_revision, "committed filter revision")?;
    }
    committed.page = next.page.map(|page| committed_page(page, pre_page_count));
    Ok(committed)
}

/// How a computed query differs from the snapshot it was computed over.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct QueryShift {
    pub(super) delta: QueryDelta,
    /// The pre-page order differs as a sequence.
    pub(super) order_changed: bool,
    /// A filter change left a different set of rows before paging.
    pub(super) membership_changed: bool,
}

/// A computed query ready to commit: its arrays already shared and its
/// difference from the base snapshot already measured. Built on the
/// blocking pool, so committing it under `mutation` does no pass over rows.
pub(super) struct PreparedQuery {
    display: Arc<[usize]>,
    query_display: Arc<[usize]>,
    shift: QueryShift,
}

/// Measure `computed` against `base`, the snapshot it was computed over, and
/// share its arrays. O(n) in the pre-page length: a slice compare, the two
/// `Vec` to `Arc<[usize]>` copies, and two hash sets on a filter change whose
/// order moved. It runs in `compute_job` on the blocking pool, never while
/// `mutation` is held (the UI thread takes `mutation` on every admission).
pub(super) fn prepare_query<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    base: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
    next: &QueryConfig<CellInput, ColumnKey>,
    computed: ComputedDisplay,
) -> PreparedQuery
where
    CellInput: Send + Sync + 'static,
{
    let delta = base.query.delta(next);
    let order_changed = base.query_display.as_ref() != computed.pre_page.as_slice();
    // Equal sequences hold equal sets, so the sets are built only when the
    // order moved. Display indices are unique, so a length change is a
    // membership change.
    let membership_changed = delta.filter
        && order_changed
        && (base.query_display.len() != computed.pre_page.len() || {
            let old_set: FxHashSet<_> = base.query_display.iter().copied().collect();
            let new_set: FxHashSet<_> = computed.pre_page.iter().copied().collect();
            old_set != new_set
        });
    PreparedQuery {
        display: computed.display.into(),
        query_display: computed.pre_page.into(),
        shift: QueryShift {
            delta,
            order_changed,
            membership_changed,
        },
    }
}

/// What a worker-computed query changes in the next snapshot.
pub(super) struct QueryCommit<ColumnKey: TableKey> {
    pub(super) display: Arc<[usize]>,
    pub(super) query_display: Arc<[usize]>,
    pub(super) revisions: DataRevisions,
    pub(super) demand_generation: u64,
    pub(super) committed: CommittedDataState<ColumnKey>,
    pub(super) kind: DataChangeKind<ColumnKey>,
}

/// Commit `prepared` over `current`, the published snapshot. The caller
/// holds `mutation` and has checked (pointer checks) that `current` still
/// holds the rows and the `query_display` the job was prepared against, so
/// the shift measured off-lock still holds. Cost: revision arithmetic and
/// `committed_after` (O(sort keys)); no pass over rows.
/// Ordering moves on a sort or page change or a new pre-page order; the
/// universe moves on a page change or a filter that changed membership.
pub(super) fn prepare_query_commit<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    current: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
    next: &QueryConfig<CellInput, ColumnKey>,
    prepared: PreparedQuery,
) -> Result<QueryCommit<ColumnKey>, TableDataError>
where
    CellInput: Send + Sync + 'static,
{
    let PreparedQuery {
        display,
        query_display,
        shift,
    } = prepared;
    let QueryShift {
        delta,
        order_changed,
        membership_changed,
    } = shift;
    // O(sort keys). Holds because every store that changes the query also
    // stores a freshly allocated `query_display` (a query commit, `replace`),
    // `refresh` clones both, and the caller checked `query_display` is the
    // `Arc` the shift was measured against.
    debug_assert_eq!(
        current.query.delta(next),
        delta,
        "the query shift was measured against another query"
    );
    let mut revisions = current.revisions;
    if delta.sort || delta.page || order_changed {
        revisions.ordering = checked_next(revisions.ordering, "data ordering revision")?;
    }
    if delta.page || membership_changed {
        revisions.universe = checked_next(revisions.universe, "data universe revision")?;
    }
    let committed = committed_after(&current.committed, next, delta, query_display.len())?;
    let kind = if delta.page || membership_changed {
        DataChangeKind::Universe
    } else if delta.sort || order_changed {
        DataChangeKind::Ordering
    } else {
        DataChangeKind::Reset
    };
    Ok(QueryCommit {
        display,
        query_display,
        revisions,
        demand_generation: checked_next(current.demand_generation, "data demand generation")?,
        committed,
        kind,
    })
}

/// Rows a job computed on the blocking pool, ready to commit over the
/// snapshot it computed against. The arrays are shared and the committed
/// metadata recomputed; revisions and the demand generation are bumps,
/// applied under `mutation` to the published snapshot (a `refresh` may have
/// moved its generation meanwhile). O(1) to commit.
pub(super) struct PreparedRows<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    pub(super) rows: RowStore<CellInput, RowKey>,
    pub(super) display: Arc<[usize]>,
    pub(super) query_display: Arc<[usize]>,
    pub(super) committed: CommittedDataState<ColumnKey>,
    pub(super) bumps: RowBumps,
    pub(super) kind: DataChangeKind<ColumnKey>,
}

/// Which revisions, and whether the demand generation, a rows commit moves.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct RowBumps {
    pub(super) content: bool,
    pub(super) ordering: bool,
    pub(super) universe: bool,
    pub(super) generation: bool,
}

impl RowBumps {
    /// `revisions` and `generation` after these bumps.
    pub(super) fn apply(
        self,
        revisions: DataRevisions,
        generation: u64,
    ) -> Result<(DataRevisions, u64), TableDataError> {
        let mut revisions = revisions;
        if self.content {
            revisions.content = checked_next(revisions.content, "data content revision")?;
        }
        if self.ordering {
            revisions.ordering = checked_next(revisions.ordering, "data ordering revision")?;
        }
        if self.universe {
            revisions.universe = checked_next(revisions.universe, "data universe revision")?;
        }
        let generation = if self.generation {
            checked_next(generation, "data demand generation")?
        } else {
            generation
        };
        Ok((revisions, generation))
    }
}

/// Recompute `old`'s committed query over `rows`, which replace all of its
/// rows. `None` means nothing would change. O(n log n), on the blocking
/// pool: a replace never applies a pending query (the query job does).
pub(super) fn prepare_replacement<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    old: &InMemoryDataSnapshot<CellInput, RowKey, ColumnKey>,
    rows: RowStore<CellInput, RowKey>,
    comparators: &FxHashMap<ColumnKey, InMemoryComparator<CellInput>>,
) -> Result<Option<PreparedRows<CellInput, RowKey, ColumnKey>>, TableDataError>
where
    CellInput: PartialEq + Send + Sync + 'static,
{
    let query = &old.query;
    let same_membership = old.rows.live_len() == rows.live_len()
        && rows
            .live_rows()
            .all(|(_, key, _)| old.rows.storage_of(key).is_some());
    let same_order = same_membership
        && old
            .rows
            .live_rows()
            .map(|(_, key, _)| key)
            .eq(rows.live_rows().map(|(_, key, _)| key));
    let values_changed = !same_membership
        || rows.live_rows().any(|(_, key, value)| {
            old.rows
                .storage_of(key)
                .and_then(|storage| old.rows.get(storage))
                != Some(value)
        });

    let computed = compute_display_for(&rows, query, comparators);
    let old_display_keys: Vec<_> = old
        .display
        .iter()
        .filter_map(|&index| old.rows.key(index))
        .collect();
    let new_display_keys: Vec<_> = computed
        .display
        .iter()
        .filter_map(|&index| rows.key(index))
        .collect();
    let old_query_keys: Vec<_> = old
        .query_display
        .iter()
        .filter_map(|&index| old.rows.key(index))
        .collect();
    let new_query_keys: Vec<_> = computed
        .pre_page
        .iter()
        .filter_map(|&index| rows.key(index))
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

    let order_moved = !same_order || display_order_changed || query_order_changed;
    let bumps = RowBumps {
        content: values_changed,
        ordering: order_moved,
        universe: !same_membership || query_membership_changed,
        generation: !same_membership || display_order_changed || query_order_changed,
    };
    if bumps == RowBumps::default() {
        return Ok(None);
    }
    let committed = committed_after(
        &old.committed,
        query,
        QueryDelta::default(),
        computed.pre_page_count(),
    )?;
    let kind = if !same_membership || display_membership_changed || query_membership_changed {
        DataChangeKind::Universe
    } else if order_moved {
        DataChangeKind::Ordering
    } else {
        // Only values changed: the whole display range.
        DataChangeKind::Rows(smallvec::smallvec![
            AxisRange::new(TableIndex::ZERO, table_index_len(old.display.len())?).map_err(
                |error| TableDataError::invalid(format!("invalid changed range: {error}"))
            )?
        ])
    };
    Ok(Some(PreparedRows {
        rows,
        display: computed.display.into(),
        query_display: computed.pre_page.into(),
        committed,
        bumps,
        kind,
    }))
}
