use std::cmp::{Ordering as CompareOrdering, Reverse};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;

#[cfg(feature = "test-introspection")]
use std::sync::atomic::{AtomicU64, Ordering};

use kui::composites::{AxisRange, CellRange, TableIndex};
use rustc_hash::{FxHashMap, FxHashSet};

use super::persistent::{PersistentHashMap, PersistentOrderedMap, hash_map, ordered_map};
use super::{TileCacheKey, TileShape};
use crate::source::{
    CommittedDataState, DataRevisions, TableDataError, TableDataSnapshot, TableKey, TableLoadState,
};

pub(super) struct TilePayload<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    pub(super) key: TileCacheKey<ColumnKey>,
    pub(super) attempt_generation: u64,
    pub(super) rows: AxisRange,
    pub(super) row_keys: Arc<[TableLoadState<RowKey>]>,
    pub(super) columns: Arc<[ColumnKey]>,
    pub(super) cells: Arc<[TableLoadState<CellInput>]>,
    pub(super) declared_payload_bytes: usize,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct RowLookupKey {
    data_generation: u64,
    row_tile: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ActiveCellKey {
    data_generation: u64,
    row_tile: u64,
    column_tile: u64,
}

type TileMap<CellInput, RowKey, ColumnKey> =
    PersistentHashMap<TileCacheKey<ColumnKey>, Arc<TilePayload<CellInput, RowKey, ColumnKey>>>;
type RowPayloadBucket<CellInput, RowKey, ColumnKey> =
    PersistentOrderedMap<u64, Arc<TilePayload<CellInput, RowKey, ColumnKey>>>;
type RowPayloadMap<CellInput, RowKey, ColumnKey> =
    PersistentHashMap<u64, RowPayloadBucket<CellInput, RowKey, ColumnKey>>;
type ResolvedMap<CellInput, RowKey, ColumnKey> =
    PersistentHashMap<u64, Arc<ResolvedRowTile<CellInput, RowKey, ColumnKey>>>;
type ActiveCellMap<ColumnKey> = PersistentHashMap<ActiveCellKey, Arc<ActiveCellTile<ColumnKey>>>;
type ActiveStableMap<ColumnKey> = PersistentHashMap<ColumnKey, Arc<ActiveCellBucket<ColumnKey>>>;
type ActiveRowMap<ColumnKey> = PersistentHashMap<RowLookupKey, Arc<ActiveRowBucket<ColumnKey>>>;

#[derive(Clone, Copy)]
pub(super) struct ResolvedCellOwner {
    payload: NonZeroUsize,
    column_offset: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TileMemoryAccounting {
    pub(super) declared_payload_bytes: usize,
    /// Conservative authorization for the retained resolved selectors plus
    /// one private rebuild/candidate copy. This is a hard framework budget,
    /// not a claim about allocator RSS or generic key heap storage.
    pub(super) framework_structural_bytes: usize,
    pub(super) accounted_bytes: usize,
}

pub(super) fn tile_memory_accounting(
    rows: usize,
    columns: usize,
    declared_payload_bytes: usize,
) -> Result<TileMemoryAccounting, TableDataError> {
    let row_slots = rows
        .checked_mul(std::mem::size_of::<Option<NonZeroUsize>>())
        .ok_or_else(|| TableDataError::invalid("resolved row-slot reservation overflowed"))?;
    let cell_slots = rows
        .checked_mul(columns)
        .and_then(|slots| slots.checked_mul(std::mem::size_of::<Option<NonZeroUsize>>()))
        .ok_or_else(|| TableDataError::invalid("resolved cell-slot reservation overflowed"))?;
    let payload_owners = std::mem::size_of::<Arc<()>>();
    let cell_owners = columns
        .checked_mul(std::mem::size_of::<ResolvedCellOwner>())
        .ok_or_else(|| TableDataError::invalid("resolved cell-owner reservation overflowed"))?;
    let live_structural = row_slots
        .checked_add(cell_slots)
        .and_then(|bytes| bytes.checked_add(payload_owners))
        .and_then(|bytes| bytes.checked_add(cell_owners))
        .ok_or_else(|| TableDataError::invalid("resolved index reservation overflowed"))?;
    let framework_structural_bytes = live_structural
        .checked_mul(2)
        .ok_or_else(|| TableDataError::invalid("resolved rebuild reservation overflowed"))?;
    let accounted_bytes = declared_payload_bytes
        .checked_add(framework_structural_bytes)
        .ok_or_else(|| TableDataError::invalid("tile accounted byte size overflowed"))?;
    Ok(TileMemoryAccounting {
        declared_payload_bytes,
        framework_structural_bytes,
        accounted_bytes,
    })
}

struct ResolvedColumn {
    rows: Box<[Option<NonZeroUsize>]>,
}

struct BuildingResolvedColumn {
    rows: Vec<Option<NonZeroUsize>>,
}

struct ResolvedRowTile<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    exposure_generation: u64,
    row_start: u64,
    payloads: Box<[Arc<TilePayload<CellInput, RowKey, ColumnKey>>]>,
    cell_owners: Box<[ResolvedCellOwner]>,
    rows: Box<[Option<NonZeroUsize>]>,
    columns: FxHashMap<TableIndex, Arc<FxHashMap<ColumnKey, ResolvedColumn>>>,
}

#[derive(Clone)]
struct ActiveProjection<ColumnKey> {
    key: TileCacheKey<ColumnKey>,
    attempt_generation: u64,
    claim: ActiveClaim,
}

#[derive(Clone)]
enum ActiveClaim {
    Loading,
    Settled,
    Error(TableDataError),
}

#[derive(Clone)]
struct ActiveCellBucket<ColumnKey: TableKey> {
    claims: ActiveClaimSet<ColumnKey>,
}

#[derive(Clone)]
struct ActiveCellTile<ColumnKey: TableKey> {
    displays: PersistentHashMap<TableIndex, ActiveStableMap<ColumnKey>>,
}

#[derive(Clone)]
struct ActiveRowBucket<ColumnKey: TableKey> {
    claims: ActiveClaimSet<ColumnKey>,
}

#[derive(Clone)]
struct ActiveClaimSet<ColumnKey: TableKey> {
    projections: PersistentHashMap<TileCacheKey<ColumnKey>, Arc<ActiveProjection<ColumnKey>>>,
    loading: usize,
    settled: usize,
    errors: PersistentOrderedMap<u64, TableDataError>,
    resolved: ActiveLookup,
}

impl<ColumnKey: TableKey> ActiveClaimSet<ColumnKey> {
    fn new() -> Self {
        Self {
            projections: hash_map(),
            loading: 0,
            settled: 0,
            errors: ordered_map(),
            resolved: ActiveLookup::Absent,
        }
    }

    fn upsert(&mut self, projection: Arc<ActiveProjection<ColumnKey>>) {
        if let Some(previous) = self.projections.get(&projection.key).cloned() {
            self.remove_contribution(&previous);
        }
        self.add_contribution(&projection);
        if let Some(existing) = self.projections.get_mut(&projection.key) {
            *existing = projection;
        } else {
            self.projections
                .insert_mut(projection.key.clone(), projection);
        }
        self.refresh_resolved();
        self.assert_invariants();
    }

    fn remove(&mut self, key: &TileCacheKey<ColumnKey>) -> bool {
        let Some(previous) = self.projections.get(key).cloned() else {
            return false;
        };
        self.remove_contribution(&previous);
        let removed = self.projections.remove_mut(key);
        debug_assert!(removed, "selected active claim exists");
        self.refresh_resolved();
        self.assert_invariants();
        true
    }

    fn add_contribution(&mut self, projection: &ActiveProjection<ColumnKey>) {
        match &projection.claim {
            ActiveClaim::Loading => {
                self.loading = self
                    .loading
                    .checked_add(1)
                    .expect("active loading claim count cannot overflow");
            }
            ActiveClaim::Settled => {
                self.settled = self
                    .settled
                    .checked_add(1)
                    .expect("active settled claim count cannot overflow");
            }
            ActiveClaim::Error(error) => {
                debug_assert_ne!(
                    projection.attempt_generation, 0,
                    "active error claims have globally unique nonzero attempts"
                );
                self.errors
                    .insert_mut(projection.attempt_generation, error.clone());
            }
        }
    }

    fn remove_contribution(&mut self, projection: &ActiveProjection<ColumnKey>) {
        match &projection.claim {
            ActiveClaim::Loading => {
                self.loading = self
                    .loading
                    .checked_sub(1)
                    .expect("active loading claim count cannot underflow");
            }
            ActiveClaim::Settled => {
                self.settled = self
                    .settled
                    .checked_sub(1)
                    .expect("active settled claim count cannot underflow");
            }
            ActiveClaim::Error(_) => {
                let removed = self.errors.remove_mut(&projection.attempt_generation);
                debug_assert!(removed, "active error attempt exists in ordered index");
            }
        }
    }

    fn refresh_resolved(&mut self) {
        self.resolved = if self.loading > 0 {
            ActiveLookup::Loading
        } else if self.settled > 0 {
            ActiveLookup::Settled
        } else if let Some((_, error)) = self.errors.first() {
            ActiveLookup::Error(error.clone())
        } else {
            ActiveLookup::Absent
        };
    }

    fn is_empty(&self) -> bool {
        self.projections.is_empty()
    }

    fn assert_invariants(&self) {
        let aggregate = self
            .loading
            .checked_add(self.settled)
            .and_then(|count| count.checked_add(self.errors.size()))
            .expect("active claim aggregate cannot overflow");
        debug_assert_eq!(
            aggregate,
            self.projections.size(),
            "active claim aggregates exactly cover keyed projections"
        );
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ActiveLookup {
    Inactive,
    Absent,
    Loading,
    Settled,
    Error(TableDataError),
}

struct SnapshotState<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    tiles: TileMap<CellInput, RowKey, ColumnKey>,
    row_payloads: RowPayloadMap<CellInput, RowKey, ColumnKey>,
    resolved: ResolvedMap<CellInput, RowKey, ColumnKey>,
    active_cells: ActiveCellMap<ColumnKey>,
    active_rows: ActiveRowMap<ColumnKey>,
    tile_bytes: usize,
    material_identity: Arc<()>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Clone
    for SnapshotState<CellInput, RowKey, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            tiles: self.tiles.clone(),
            row_payloads: self.row_payloads.clone(),
            resolved: self.resolved.clone(),
            active_cells: self.active_cells.clone(),
            active_rows: self.active_rows.clone(),
            tile_bytes: self.tile_bytes,
            material_identity: Arc::clone(&self.material_identity),
        }
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Default
    for SnapshotState<CellInput, RowKey, ColumnKey>
{
    fn default() -> Self {
        Self {
            tiles: hash_map(),
            row_payloads: hash_map(),
            resolved: hash_map(),
            active_cells: hash_map(),
            active_rows: hash_map(),
            tile_bytes: 0,
            material_identity: Arc::new(()),
        }
    }
}

#[derive(Clone, Copy)]
struct ColumnInterval {
    start: u64,
    end: u64,
}

#[derive(Clone)]
struct BudgetPointIndex {
    endpoints: Arc<Vec<u64>>,
    base: usize,
    nodes: Arc<Vec<Arc<Vec<ColumnInterval>>>>,
    #[cfg(feature = "test-introspection")]
    region_count: usize,
}

impl BudgetPointIndex {
    fn empty() -> Self {
        Self {
            endpoints: Arc::new(Vec::new()),
            base: 0,
            nodes: Arc::new(Vec::new()),
            #[cfg(feature = "test-introspection")]
            region_count: 0,
        }
    }

    fn contains(&self, row: TableIndex, column: TableIndex) -> bool {
        if self.endpoints.len() < 2
            || row.get() < self.endpoints[0]
            || row.get() >= self.endpoints[self.endpoints.len() - 1]
        {
            return false;
        }
        let slab = self
            .endpoints
            .partition_point(|endpoint| *endpoint <= row.get())
            - 1;
        let mut node = self.base + slab;
        loop {
            let intervals = &self.nodes[node];
            let candidate = intervals.partition_point(|interval| interval.start <= column.get());
            if candidate > 0 && column.get() < intervals[candidate - 1].end {
                return true;
            }
            if node == 1 {
                return false;
            }
            node /= 2;
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum BudgetIndexBuildPhase {
    CollectRegions,
    MergeRows,
    OrderEndpoints,
    InitializeNodes,
    InsertRegions,
    FreezeNodes,
    Complete,
}

/// Private, fuel-driven construction result for rejected-demand lookup.
///
/// Every input region, ordered endpoint, segment-tree node, membership entry,
/// and normalized interval is visited by a distinct `advance` call. The
/// finished vectors remain owned by `Arc<Vec<_>>`, so publishing them is an
/// O(1) root swap rather than a final slice conversion or bulk copy.
pub(super) struct BudgetIndexBuild {
    regions: Arc<Vec<CellRange>>,
    rows: Arc<Vec<AxisRange>>,
    points: BudgetPointIndex,
}

pub(super) struct BudgetIndexBuildCursor {
    regions: Arc<Vec<CellRange>>,
    phase: BudgetIndexBuildPhase,
    region: usize,
    row_intervals: BTreeMap<u64, u64>,
    current_row: Option<(u64, u64)>,
    rows: Vec<AxisRange>,
    endpoint_set: BTreeSet<u64>,
    endpoints: Vec<u64>,
    base: usize,
    node_count: usize,
    node_work: VecDeque<BTreeMap<u64, u64>>,
    insert_interval: Option<ColumnInterval>,
    insert_left: usize,
    insert_right: usize,
    nodes: Vec<Arc<Vec<ColumnInterval>>>,
    freeze_work: Option<BTreeMap<u64, u64>>,
    freeze_normalized: Vec<ColumnInterval>,
}

impl BudgetIndexBuildCursor {
    pub(super) fn new(regions: Arc<Vec<CellRange>>) -> Self {
        Self {
            regions,
            phase: BudgetIndexBuildPhase::CollectRegions,
            region: 0,
            row_intervals: BTreeMap::new(),
            current_row: None,
            rows: Vec::new(),
            endpoint_set: BTreeSet::new(),
            endpoints: Vec::new(),
            base: 0,
            node_count: 0,
            node_work: VecDeque::new(),
            insert_interval: None,
            insert_left: 0,
            insert_right: 0,
            nodes: Vec::new(),
            freeze_work: None,
            freeze_normalized: Vec::new(),
        }
    }

    /// Advances exactly one bounded construction unit. Returns `true` only
    /// after every variable-size scratch collection has been drained.
    #[allow(clippy::too_many_lines)]
    pub(super) fn advance(&mut self) -> bool {
        match self.phase {
            BudgetIndexBuildPhase::CollectRegions => {
                let Some(region) = self.regions.get(self.region) else {
                    self.phase = BudgetIndexBuildPhase::MergeRows;
                    return false;
                };
                let row_start = region.rows.start().get();
                let row_end = region.rows.end_exclusive().get();
                self.endpoint_set.insert(row_start);
                self.endpoint_set.insert(row_end);
                self.row_intervals
                    .entry(row_start)
                    .and_modify(|existing| *existing = (*existing).max(row_end))
                    .or_insert(row_end);
                self.region += 1;
            }
            BudgetIndexBuildPhase::MergeRows => {
                if let Some((start, end)) = self.row_intervals.pop_first() {
                    if let Some((current_start, current_end)) = self.current_row {
                        if start <= current_end {
                            self.current_row = Some((current_start, current_end.max(end)));
                        } else {
                            self.rows.push(
                                AxisRange::from_u64(current_start, current_end)
                                    .expect("collected budget rows remain non-empty"),
                            );
                            self.current_row = Some((start, end));
                        }
                    } else {
                        self.current_row = Some((start, end));
                    }
                } else if let Some((start, end)) = self.current_row.take() {
                    self.rows.push(
                        AxisRange::from_u64(start, end)
                            .expect("collected budget rows remain non-empty"),
                    );
                } else {
                    self.phase = BudgetIndexBuildPhase::OrderEndpoints;
                }
            }
            BudgetIndexBuildPhase::OrderEndpoints => {
                if let Some(endpoint) = self.endpoint_set.pop_first() {
                    self.endpoints.push(endpoint);
                } else if self.endpoints.len() < 2 {
                    self.phase = BudgetIndexBuildPhase::Complete;
                } else {
                    let slabs = self.endpoints.len() - 1;
                    self.base = slabs
                        .checked_next_power_of_two()
                        .expect("validated budget-region bound fits a point-index base");
                    self.node_count = self
                        .base
                        .checked_mul(2)
                        .expect("validated budget-region bound fits point-index nodes");
                    self.phase = BudgetIndexBuildPhase::InitializeNodes;
                }
            }
            BudgetIndexBuildPhase::InitializeNodes => {
                if self.node_work.len() < self.node_count {
                    self.node_work.push_back(BTreeMap::new());
                } else {
                    self.region = 0;
                    self.phase = BudgetIndexBuildPhase::InsertRegions;
                }
            }
            BudgetIndexBuildPhase::InsertRegions => {
                if self.insert_interval.is_none() {
                    let Some(region) = self.regions.get(self.region) else {
                        self.phase = BudgetIndexBuildPhase::FreezeNodes;
                        return false;
                    };
                    self.insert_left = self
                        .endpoints
                        .binary_search(&region.rows.start().get())
                        .expect("budget row start was indexed")
                        + self.base;
                    self.insert_right = self
                        .endpoints
                        .binary_search(&region.rows.end_exclusive().get())
                        .expect("budget row end was indexed")
                        + self.base;
                    self.insert_interval = Some(ColumnInterval {
                        start: region.columns.start().get(),
                        end: region.columns.end_exclusive().get(),
                    });
                    return false;
                }
                if self.insert_left >= self.insert_right {
                    self.insert_interval = None;
                    self.region += 1;
                    return false;
                }
                let interval = self
                    .insert_interval
                    .expect("active region has a column interval");
                let node = if self.insert_left & 1 == 1 {
                    let node = self.insert_left;
                    self.insert_left += 1;
                    Some(node)
                } else if self.insert_right & 1 == 1 {
                    self.insert_right -= 1;
                    Some(self.insert_right)
                } else {
                    None
                };
                if let Some(node) = node {
                    self.node_work[node]
                        .entry(interval.start)
                        .and_modify(|existing| *existing = (*existing).max(interval.end))
                        .or_insert(interval.end);
                } else {
                    self.insert_left /= 2;
                    self.insert_right /= 2;
                }
            }
            BudgetIndexBuildPhase::FreezeNodes => {
                if self.freeze_work.is_none() {
                    let Some(work) = self.node_work.pop_front() else {
                        self.phase = BudgetIndexBuildPhase::Complete;
                        return false;
                    };
                    self.freeze_work = Some(work);
                    self.freeze_normalized.clear();
                    return false;
                }
                let work = self
                    .freeze_work
                    .as_mut()
                    .expect("selected node remains live while freezing");
                if let Some((start, end)) = work.pop_first() {
                    if let Some(last) = self.freeze_normalized.last_mut()
                        && start <= last.end
                    {
                        last.end = last.end.max(end);
                    } else {
                        self.freeze_normalized.push(ColumnInterval { start, end });
                    }
                } else {
                    self.freeze_work = None;
                    self.nodes
                        .push(Arc::new(std::mem::take(&mut self.freeze_normalized)));
                }
            }
            BudgetIndexBuildPhase::Complete => return true,
        }
        false
    }

    pub(super) fn finish(self) -> BudgetIndexBuild {
        assert!(
            self.phase == BudgetIndexBuildPhase::Complete,
            "budget point index may only publish after construction completes"
        );
        debug_assert!(self.row_intervals.is_empty());
        debug_assert!(self.endpoint_set.is_empty());
        debug_assert!(self.node_work.is_empty());
        debug_assert!(self.freeze_work.is_none());
        BudgetIndexBuild {
            #[cfg(feature = "test-introspection")]
            points: BudgetPointIndex {
                endpoints: Arc::new(self.endpoints),
                base: self.base,
                nodes: Arc::new(self.nodes),
                region_count: self.regions.len(),
            },
            #[cfg(not(feature = "test-introspection"))]
            points: BudgetPointIndex {
                endpoints: Arc::new(self.endpoints),
                base: self.base,
                nodes: Arc::new(self.nodes),
            },
            regions: self.regions,
            rows: Arc::new(self.rows),
        }
    }
}

pub(super) struct TiledSnapshot<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    row_count: TableIndex,
    revisions: DataRevisions,
    data_generation: u64,
    shape: TileShape,
    committed: CommittedDataState<ColumnKey>,
    state: SnapshotState<CellInput, RowKey, ColumnKey>,
    budget_regions: Arc<Vec<CellRange>>,
    budget_rows: Arc<Vec<AxisRange>>,
    budget_points: BudgetPointIndex,
    budget_error: Option<TableDataError>,
    terminal_error: Option<TableDataError>,
    #[cfg(feature = "test-introspection")]
    lookup_operations: Arc<AtomicU64>,
}

/// One cache-local copy-on-write mutation transaction.
///
/// Payload and active-state updates path-copy only touched persistent
/// HAMT/RB-tree branches. Row resolution is deferred until `finish`, so every
/// affected row tile is rebuilt once even when one batch inserts and evicts
/// several projections.
pub(super) struct SnapshotTxn<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    base: Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>>,
    state: SnapshotState<CellInput, RowKey, ColumnKey>,
    dirty_row_tiles: FxHashSet<u64>,
    dirty_row_order: std::collections::VecDeque<u64>,
    row_rebuild: Option<RowRebuildCursor<CellInput, RowKey, ColumnKey>>,
    active_mutations: std::collections::VecDeque<ActiveMutation<ColumnKey>>,
}

enum ActiveMutation<ColumnKey> {
    Upsert {
        projection: Arc<ActiveProjection<ColumnKey>>,
        column: usize,
        row_pending: bool,
    },
    Remove {
        key: TileCacheKey<ColumnKey>,
        column: usize,
        row_pending: bool,
    },
}

enum RowRebuildPhase {
    CountSelectPayload,
    CountColumns,
    InitRows,
    SelectPayload,
    PayloadRows,
    PayloadCells,
    FinalizeStable,
    FinalizeDisplay,
    Complete,
}

struct RowRebuildCursor<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    row_tile: u64,
    data_generation: u64,
    block_start: u64,
    block_len: usize,
    payloads: Option<RowPayloadBucket<CellInput, RowKey, ColumnKey>>,
    eligible_payloads: usize,
    eligible_cell_owners: usize,
    count_last_attempt: Option<u64>,
    count_payload: Option<Arc<TilePayload<CellInput, RowKey, ColumnKey>>>,
    count_column: usize,
    payload_owners: Vec<Arc<TilePayload<CellInput, RowKey, ColumnKey>>>,
    cell_owners: Vec<ResolvedCellOwner>,
    last_attempt: Option<u64>,
    current_payload: Option<Arc<TilePayload<CellInput, RowKey, ColumnKey>>>,
    current_payload_selector: Option<NonZeroUsize>,
    current_cell_owner: Option<NonZeroUsize>,
    phase: RowRebuildPhase,
    rows: Vec<Option<NonZeroUsize>>,
    columns_work: FxHashMap<TableIndex, FxHashMap<ColumnKey, BuildingResolvedColumn>>,
    stable_order: std::collections::VecDeque<(TableIndex, ColumnKey)>,
    display_order: std::collections::VecDeque<TableIndex>,
    final_columns_work: FxHashMap<TableIndex, FxHashMap<ColumnKey, ResolvedColumn>>,
    final_columns: FxHashMap<TableIndex, Arc<FxHashMap<ColumnKey, ResolvedColumn>>>,
    column: usize,
    row: usize,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    RowRebuildCursor<CellInput, RowKey, ColumnKey>
{
    fn new(
        state: &SnapshotState<CellInput, RowKey, ColumnKey>,
        row_count: TableIndex,
        shape: TileShape,
        data_generation: u64,
        row_tile: u64,
    ) -> Self {
        let payloads = state.row_payloads.get(&row_tile).cloned();
        let block_start = u128::from(row_tile)
            .checked_mul(u128::from(shape.rows))
            .filter(|start| *start < u128::from(row_count.get()))
            .map_or(0, |start| start as u64);
        let block_len = if payloads.is_some()
            && u128::from(row_tile)
                .checked_mul(u128::from(shape.rows))
                .is_some_and(|start| start < u128::from(row_count.get()))
        {
            let block_end = u128::from(block_start)
                .saturating_add(u128::from(shape.rows))
                .min(u128::from(row_count.get())) as u64;
            usize::try_from(block_end - block_start)
                .expect("tile row count was validated against host indexing")
        } else {
            0
        };
        let phase = if payloads.is_some() && block_len > 0 {
            RowRebuildPhase::CountSelectPayload
        } else {
            RowRebuildPhase::Complete
        };
        Self {
            row_tile,
            data_generation,
            block_start,
            block_len,
            payloads,
            eligible_payloads: 0,
            eligible_cell_owners: 0,
            count_last_attempt: None,
            count_payload: None,
            count_column: 0,
            payload_owners: Vec::new(),
            cell_owners: Vec::new(),
            last_attempt: None,
            current_payload: None,
            current_payload_selector: None,
            current_cell_owner: None,
            phase,
            rows: Vec::with_capacity(block_len),
            columns_work: FxHashMap::default(),
            stable_order: std::collections::VecDeque::new(),
            display_order: std::collections::VecDeque::new(),
            final_columns_work: FxHashMap::default(),
            final_columns: FxHashMap::default(),
            column: 0,
            row: 0,
        }
    }

    /// Resolves one row-tile stage per call; keeping its phases together makes
    /// the atomic scratch-to-persistent-state transition auditable.
    #[allow(clippy::too_many_lines)]
    fn advance(&mut self, state: &mut SnapshotState<CellInput, RowKey, ColumnKey>) -> bool {
        match self.phase {
            RowRebuildPhase::CountSelectPayload => {
                let payloads = self
                    .payloads
                    .as_ref()
                    .expect("owner pre-count has a row bucket");
                let next = if let Some(last) = self.count_last_attempt {
                    payloads
                        .range((Excluded(last), Unbounded))
                        .next()
                        .map(|(attempt, payload)| (*attempt, Arc::clone(payload)))
                } else {
                    payloads
                        .first()
                        .map(|(attempt, payload)| (*attempt, Arc::clone(payload)))
                };
                let Some((attempt, payload)) = next else {
                    self.payload_owners = Vec::with_capacity(self.eligible_payloads);
                    self.cell_owners = Vec::with_capacity(self.eligible_cell_owners);
                    self.phase = RowRebuildPhase::InitRows;
                    return false;
                };
                self.count_last_attempt = Some(attempt);
                if payload.key.data_generation <= self.data_generation {
                    self.eligible_payloads = self
                        .eligible_payloads
                        .checked_add(1)
                        .expect("cache-bounded payload owner count cannot overflow");
                    self.count_payload = Some(payload);
                    self.count_column = 0;
                    self.phase = RowRebuildPhase::CountColumns;
                }
            }
            RowRebuildPhase::CountColumns => {
                let payload = self
                    .count_payload
                    .as_ref()
                    .expect("owner pre-count has a selected payload");
                if payload.key.columns.get(self.count_column).is_some() {
                    self.eligible_cell_owners = self
                        .eligible_cell_owners
                        .checked_add(1)
                        .expect("cache-bounded cell-owner count cannot overflow");
                    self.count_column += 1;
                } else {
                    self.count_payload = None;
                    self.phase = RowRebuildPhase::CountSelectPayload;
                }
            }
            RowRebuildPhase::InitRows => {
                if self.rows.len() < self.block_len {
                    self.rows.push(None);
                } else {
                    self.phase = RowRebuildPhase::SelectPayload;
                }
            }
            RowRebuildPhase::SelectPayload => {
                let payloads = self
                    .payloads
                    .as_ref()
                    .expect("payload selection has a row bucket");
                let next = if let Some(last) = self.last_attempt {
                    payloads
                        .range((Excluded(last), Unbounded))
                        .next()
                        .map(|(attempt, payload)| (*attempt, Arc::clone(payload)))
                } else {
                    payloads
                        .first()
                        .map(|(attempt, payload)| (*attempt, Arc::clone(payload)))
                };
                let Some((attempt, payload)) = next else {
                    self.phase = RowRebuildPhase::FinalizeStable;
                    return false;
                };
                self.last_attempt = Some(attempt);
                self.row = 0;
                self.column = 0;
                if payload.key.data_generation <= self.data_generation {
                    let selector = NonZeroUsize::new(
                        self.payload_owners
                            .len()
                            .checked_add(1)
                            .expect("resolved payload selector cannot overflow"),
                    )
                    .expect("resolved payload selectors are one based");
                    self.payload_owners.push(Arc::clone(&payload));
                    self.current_payload_selector = Some(selector);
                    self.current_payload = Some(payload);
                    self.phase = RowRebuildPhase::PayloadRows;
                }
            }
            RowRebuildPhase::PayloadRows => {
                let payload = self
                    .current_payload
                    .as_ref()
                    .expect("row traversal has a selected payload");
                let Some(_) = payload.row_keys.get(self.row) else {
                    self.row = 0;
                    self.column = 0;
                    self.phase = RowRebuildPhase::PayloadCells;
                    return false;
                };
                let absolute_row = payload.rows.start().get().saturating_add(self.row as u64);
                if let Some(block_offset) = absolute_row
                    .checked_sub(self.block_start)
                    .and_then(|offset| usize::try_from(offset).ok())
                    .filter(|offset| *offset < self.block_len)
                {
                    let candidate = self
                        .current_payload_selector
                        .expect("selected payload has a one-based owner selector");
                    let replace = self.rows[block_offset].is_none_or(|existing| {
                        let existing = self
                            .payload_owners
                            .get(existing.get() - 1)
                            .expect("row winner selector points at a payload owner");
                        compare_row_payloads(
                            payload,
                            self.row,
                            existing,
                            block_offset,
                            self.block_start,
                            self.data_generation,
                        )
                        .is_lt()
                    });
                    if replace {
                        self.rows[block_offset] = Some(candidate);
                    }
                }
                self.row += 1;
            }
            RowRebuildPhase::PayloadCells => {
                let payload = self
                    .current_payload
                    .as_ref()
                    .expect("cell traversal has a selected payload");
                let Some((display, stable)) = payload.key.columns.get(self.column) else {
                    self.current_payload = None;
                    self.current_payload_selector = None;
                    self.current_cell_owner = None;
                    self.column = 0;
                    self.row = 0;
                    self.phase = RowRebuildPhase::SelectPayload;
                    return false;
                };
                let row_len = usize::try_from(payload.rows.len())
                    .expect("validated payload row length fits usize");
                if self.row >= row_len {
                    self.column += 1;
                    self.row = 0;
                    return false;
                }
                if self.row == 0 {
                    let display_new = !self.columns_work.contains_key(display);
                    if display_new {
                        self.display_order.push_back(*display);
                    }
                    let stable_new = !self
                        .columns_work
                        .get(display)
                        .is_some_and(|columns| columns.contains_key(stable));
                    if stable_new {
                        self.stable_order.push_back((*display, stable.clone()));
                    }
                    self.columns_work
                        .entry(*display)
                        .or_default()
                        .entry(stable.clone())
                        .or_insert_with(|| BuildingResolvedColumn {
                            rows: Vec::with_capacity(self.block_len),
                        });
                    let owner = NonZeroUsize::new(
                        self.cell_owners
                            .len()
                            .checked_add(1)
                            .expect("resolved cell-owner selector cannot overflow"),
                    )
                    .expect("resolved cell-owner selectors are one based");
                    self.cell_owners.push(ResolvedCellOwner {
                        payload: self
                            .current_payload_selector
                            .expect("cell traversal has a payload selector"),
                        column_offset: self.column,
                    });
                    self.current_cell_owner = Some(owner);
                }
                let absolute_row = payload.rows.start().get().saturating_add(self.row as u64);
                if let Some(block_offset) = absolute_row
                    .checked_sub(self.block_start)
                    .and_then(|offset| usize::try_from(offset).ok())
                    .filter(|offset| *offset < self.block_len)
                {
                    let candidate = self
                        .current_cell_owner
                        .expect("selected stable column has a cell-owner selector");
                    let resolved = self
                        .columns_work
                        .get_mut(display)
                        .and_then(|columns| columns.get_mut(stable))
                        .expect("selected stable column was initialized once");
                    debug_assert!(
                        block_offset <= resolved.rows.len(),
                        "validated row-tile payloads cover one canonical full row block"
                    );
                    if block_offset == resolved.rows.len() {
                        resolved.rows.push(Some(candidate));
                    } else {
                        let replace = resolved.rows[block_offset].is_none_or(|existing| {
                            let existing_owner = self
                                .cell_owners
                                .get(existing.get() - 1)
                                .expect("cell winner selector points at a column owner");
                            let existing_payload = self
                                .payload_owners
                                .get(existing_owner.payload.get() - 1)
                                .expect("cell owner points at a payload owner");
                            compare_cell_payloads(
                                payload,
                                self.row,
                                self.column,
                                existing_payload,
                                block_offset,
                                existing_owner.column_offset,
                                self.block_start,
                                self.data_generation,
                            )
                            .is_lt()
                        });
                        if replace {
                            resolved.rows[block_offset] = Some(candidate);
                        }
                    }
                }
                self.row += 1;
            }
            RowRebuildPhase::FinalizeStable => {
                if let Some((display, stable)) = self.stable_order.pop_front() {
                    let column = self
                        .columns_work
                        .get_mut(&display)
                        .and_then(|columns| columns.remove(&stable))
                        .expect("stable-column finalization has exact build state");
                    self.final_columns_work.entry(display).or_default().insert(
                        stable,
                        ResolvedColumn {
                            rows: column.rows.into_boxed_slice(),
                        },
                    );
                } else {
                    self.phase = RowRebuildPhase::FinalizeDisplay;
                }
            }
            RowRebuildPhase::FinalizeDisplay => {
                if let Some(display) = self.display_order.pop_front() {
                    let columns = self
                        .final_columns_work
                        .remove(&display)
                        .expect("display finalization has stable columns");
                    self.final_columns.insert(display, Arc::new(columns));
                } else {
                    self.phase = RowRebuildPhase::Complete;
                }
            }
            RowRebuildPhase::Complete => {
                if self.payloads.is_none() || self.block_len == 0 {
                    state.resolved.remove_mut(&self.row_tile);
                } else {
                    state.resolved.insert_mut(
                        self.row_tile,
                        Arc::new(ResolvedRowTile {
                            exposure_generation: self.data_generation,
                            row_start: self.block_start,
                            payloads: std::mem::take(&mut self.payload_owners).into_boxed_slice(),
                            cell_owners: std::mem::take(&mut self.cell_owners).into_boxed_slice(),
                            rows: std::mem::take(&mut self.rows).into_boxed_slice(),
                            columns: std::mem::take(&mut self.final_columns),
                        }),
                    );
                }
                return true;
            }
        }
        false
    }

    #[cfg(test)]
    fn scratch_capacity_bytes_for_test(&self) -> usize {
        let selector_size = std::mem::size_of::<Option<NonZeroUsize>>();
        let payload_owner_size = std::mem::size_of::<Arc<()>>();
        let cell_owner_size = std::mem::size_of::<ResolvedCellOwner>();
        let building_selectors = self
            .columns_work
            .values()
            .flat_map(|columns| columns.values())
            .map(|column| column.rows.capacity())
            .sum::<usize>();
        let frozen_selectors = self
            .final_columns_work
            .values()
            .flat_map(|columns| columns.values())
            .map(|column| column.rows.len())
            .chain(
                self.final_columns
                    .values()
                    .flat_map(|columns| columns.values())
                    .map(|column| column.rows.len()),
            )
            .sum::<usize>();
        self.rows
            .capacity()
            .checked_add(building_selectors)
            .and_then(|slots| slots.checked_add(frozen_selectors))
            .and_then(|slots| slots.checked_mul(selector_size))
            .and_then(|bytes| {
                self.payload_owners
                    .capacity()
                    .checked_mul(payload_owner_size)
                    .and_then(|owners| bytes.checked_add(owners))
            })
            .and_then(|bytes| {
                self.cell_owners
                    .capacity()
                    .checked_mul(cell_owner_size)
                    .and_then(|owners| bytes.checked_add(owners))
            })
            .expect("cache-bounded rebuild scratch bytes cannot overflow")
    }

    #[cfg(test)]
    fn authorized_live_structural_bytes_for_test(&self) -> usize {
        self.payloads
            .as_ref()
            .into_iter()
            .flat_map(|payloads| payloads.values())
            .filter(|payload| payload.key.data_generation <= self.data_generation)
            .map(|payload| {
                tile_memory_accounting(
                    payload.row_keys.len(),
                    payload.columns.len(),
                    payload.declared_payload_bytes,
                )
                .unwrap()
                .framework_structural_bytes
                    / 2
            })
            .sum()
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> SnapshotTxn<CellInput, RowKey, ColumnKey> {
    pub(super) fn advance_one_active_mutation(&mut self) -> bool {
        let Some(mutation) = self.active_mutations.front_mut() else {
            return false;
        };
        let complete = match mutation {
            ActiveMutation::Upsert {
                projection,
                column,
                row_pending,
            } => {
                if let Some((display, stable)) = projection.key.columns.get(*column) {
                    upsert_active_cell(&mut self.state, Arc::clone(projection), *display, stable);
                    *column += 1;
                    false
                } else if *row_pending {
                    upsert_active_row(&mut self.state, Arc::clone(projection));
                    *row_pending = false;
                    true
                } else {
                    true
                }
            }
            ActiveMutation::Remove {
                key,
                column,
                row_pending,
            } => {
                if let Some((display, stable)) = key.columns.get(*column) {
                    remove_active_cell(&mut self.state, key, *display, stable);
                    *column += 1;
                    false
                } else if *row_pending {
                    remove_active_row(&mut self.state, key);
                    *row_pending = false;
                    true
                } else {
                    true
                }
            }
        };
        if complete {
            self.active_mutations.pop_front();
        }
        true
    }

    pub(super) fn has_active_mutations(&self) -> bool {
        !self.active_mutations.is_empty()
    }

    fn enqueue_active_upsert(
        &mut self,
        key: TileCacheKey<ColumnKey>,
        attempt_generation: u64,
        claim: ActiveClaim,
    ) {
        self.state.material_identity = Arc::new(());
        self.active_mutations.push_back(ActiveMutation::Upsert {
            projection: Arc::new(ActiveProjection {
                key,
                attempt_generation,
                claim,
            }),
            column: 0,
            row_pending: true,
        });
    }

    /// Rebuild at most one row-tile secondary index.
    ///
    /// Planning commits call this once per unit of fuel so a cache-reuse
    /// transaction cannot hide an O(number of touched row tiles) finalizer.
    pub(super) fn rebuild_one_dirty_row(&mut self) -> bool {
        if self.row_rebuild.is_none() {
            let Some(row_tile) = self.dirty_row_order.pop_front() else {
                return false;
            };
            debug_assert!(self.dirty_row_tiles.remove(&row_tile));
            self.row_rebuild = Some(RowRebuildCursor::new(
                &self.state,
                self.base.row_count,
                self.base.shape,
                self.base.data_generation,
                row_tile,
            ));
        }
        let complete = self
            .row_rebuild
            .as_mut()
            .expect("row rebuild was initialized")
            .advance(&mut self.state);
        if complete {
            self.row_rebuild = None;
        }
        true
    }

    pub(super) fn has_dirty_rows(&self) -> bool {
        self.row_rebuild.is_some() || !self.dirty_row_tiles.is_empty()
    }

    pub(super) fn with_payload(&mut self, payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>) {
        self.insert_cached_payload(Arc::clone(&payload));
        self.enqueue_active_upsert(
            payload.key.clone(),
            payload.attempt_generation,
            ActiveClaim::Settled,
        );
        self.mark_dirty_row(payload.key.coordinate.row_tile);
    }

    pub(super) fn with_stale_payload(
        &mut self,
        key: &TileCacheKey<ColumnKey>,
        payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    ) {
        debug_assert_eq!(key.coordinate, payload.key.coordinate);
        debug_assert_eq!(key.columns, payload.key.columns);
        self.insert_cached_payload(Arc::clone(&payload));
        self.enqueue_active_upsert(key.clone(), 0, ActiveClaim::Loading);
        self.mark_dirty_row(payload.key.coordinate.row_tile);
    }

    pub(super) fn without_active_key(&mut self, key: &TileCacheKey<ColumnKey>) {
        self.state.material_identity = Arc::new(());
        self.active_mutations.push_back(ActiveMutation::Remove {
            key: key.clone(),
            column: 0,
            row_pending: true,
        });
    }

    pub(super) fn with_key_loading(&mut self, key: &TileCacheKey<ColumnKey>) {
        self.enqueue_active_upsert(key.clone(), 0, ActiveClaim::Loading);
    }

    pub(super) fn with_key_error(
        &mut self,
        key: &TileCacheKey<ColumnKey>,
        attempt_generation: u64,
        error: TableDataError,
    ) {
        self.enqueue_active_upsert(key.clone(), attempt_generation, ActiveClaim::Error(error));
    }

    pub(super) fn without_cached_payload(
        &mut self,
        payload: &Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    ) {
        self.state.material_identity = Arc::new(());
        if self
            .state
            .tiles
            .get(&payload.key)
            .is_some_and(|candidate| Arc::ptr_eq(candidate, payload))
        {
            self.state.tiles.remove_mut(&payload.key);
            self.state.tile_bytes = self
                .state
                .tile_bytes
                .checked_sub(payload.declared_payload_bytes)
                .expect("snapshot tile byte accounting cannot underflow");
            self.remove_row_payload_membership(payload);
        }
        let row_tile = payload.key.coordinate.row_tile;
        self.mark_dirty_row(row_tile);
    }

    /// Finish a transaction whose dirty rows were already rebuilt under
    /// caller-controlled fuel.
    pub(super) fn finish_rebuilt(
        self,
        revisions: DataRevisions,
    ) -> Arc<TiledSnapshot<CellInput, RowKey, ColumnKey>> {
        debug_assert!(!self.has_active_mutations());
        debug_assert!(!self.has_dirty_rows());
        self.base.with_state_generation_and_revisions(
            self.state,
            self.base.data_generation,
            revisions,
        )
    }

    fn insert_cached_payload(&mut self, payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>) {
        self.state.material_identity = Arc::new(());
        let replaced = self.state.tiles.get(&payload.key).cloned();
        if let Some(replaced) = replaced {
            self.state.tiles.remove_mut(&replaced.key);
            self.remove_row_payload_membership(&replaced);
            self.state.tile_bytes = self
                .state
                .tile_bytes
                .checked_sub(replaced.declared_payload_bytes)
                .expect("snapshot replacement bytes cannot underflow");
        }
        self.state.tile_bytes = self
            .state
            .tile_bytes
            .checked_add(payload.declared_payload_bytes)
            .expect("cache-bounded snapshot bytes fit usize");
        self.state
            .tiles
            .insert_mut(payload.key.clone(), Arc::clone(&payload));

        let row_tile = payload.key.coordinate.row_tile;
        if self.state.row_payloads.get(&row_tile).is_none() {
            self.state.row_payloads.insert_mut(row_tile, ordered_map());
        }
        self.state
            .row_payloads
            .get_mut(&row_tile)
            .expect("row payload bucket was initialized")
            .insert_mut(payload.attempt_generation, payload);
    }

    fn remove_row_payload_membership(
        &mut self,
        payload: &Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    ) {
        let row_tile = payload.key.coordinate.row_tile;
        let remove_bucket = if let Some(bucket) = self.state.row_payloads.get_mut(&row_tile) {
            if bucket
                .get(&payload.attempt_generation)
                .is_some_and(|candidate| Arc::ptr_eq(candidate, payload))
            {
                bucket.remove_mut(&payload.attempt_generation);
            }
            bucket.is_empty()
        } else {
            false
        };
        if remove_bucket {
            self.state.row_payloads.remove_mut(&row_tile);
        }
    }

    fn mark_dirty_row(&mut self, row_tile: u64) {
        if self.dirty_row_tiles.insert(row_tile) {
            self.dirty_row_order.push_back(row_tile);
        }
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> TiledSnapshot<CellInput, RowKey, ColumnKey> {
    pub(super) fn transaction(self: &Arc<Self>) -> SnapshotTxn<CellInput, RowKey, ColumnKey> {
        SnapshotTxn {
            base: Arc::clone(self),
            state: self.state.clone(),
            dirty_row_tiles: FxHashSet::default(),
            dirty_row_order: std::collections::VecDeque::new(),
            row_rebuild: None,
            active_mutations: std::collections::VecDeque::new(),
        }
    }

    pub(super) fn empty(
        row_count: TableIndex,
        revisions: DataRevisions,
        data_generation: u64,
        shape: TileShape,
    ) -> Arc<Self> {
        Arc::new(Self {
            row_count,
            revisions,
            data_generation,
            shape,
            committed: CommittedDataState::default(),
            state: SnapshotState::default(),
            budget_regions: Arc::new(Vec::new()),
            budget_rows: Arc::new(Vec::new()),
            budget_points: BudgetPointIndex::empty(),
            budget_error: None,
            terminal_error: None,
            #[cfg(feature = "test-introspection")]
            lookup_operations: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Advance generation while immediately retaining every cache-covered row
    /// and cell as stale. Active demand and budget metadata are generation-local
    /// and therefore start empty.
    pub(super) fn with_stale_generation(
        &self,
        data_generation: u64,
        revisions: DataRevisions,
    ) -> Arc<Self> {
        let mut state = self.state.clone();
        state.active_cells = hash_map();
        state.active_rows = hash_map();
        state.material_identity = Arc::new(());
        Arc::new(Self {
            row_count: self.row_count,
            revisions,
            data_generation,
            shape: self.shape,
            committed: self.committed.clone(),
            state,
            budget_regions: Arc::new(Vec::new()),
            budget_rows: Arc::new(Vec::new()),
            budget_points: BudgetPointIndex::empty(),
            budget_error: None,
            terminal_error: None,
            #[cfg(feature = "test-introspection")]
            lookup_operations: Arc::clone(&self.lookup_operations),
        })
    }

    pub(super) fn with_budget_index(
        &self,
        budget: BudgetIndexBuild,
        error: TableDataError,
        revisions: DataRevisions,
    ) -> Arc<Self> {
        Arc::new(Self {
            row_count: self.row_count,
            revisions,
            data_generation: self.data_generation,
            shape: self.shape,
            committed: self.committed.clone(),
            state: self.state.clone(),
            budget_regions: budget.regions,
            budget_rows: budget.rows,
            budget_points: budget.points,
            budget_error: Some(error),
            terminal_error: self.terminal_error.clone(),
            #[cfg(feature = "test-introspection")]
            lookup_operations: Arc::clone(&self.lookup_operations),
        })
    }

    pub(super) fn without_budget_regions(&self, revisions: DataRevisions) -> Arc<Self> {
        Arc::new(Self {
            row_count: self.row_count,
            revisions,
            data_generation: self.data_generation,
            shape: self.shape,
            committed: self.committed.clone(),
            state: self.state.clone(),
            budget_regions: Arc::new(Vec::new()),
            budget_rows: Arc::new(Vec::new()),
            budget_points: BudgetPointIndex::empty(),
            budget_error: None,
            terminal_error: self.terminal_error.clone(),
            #[cfg(feature = "test-introspection")]
            lookup_operations: Arc::clone(&self.lookup_operations),
        })
    }

    pub(super) const fn has_budget_error(&self) -> bool {
        self.budget_error.is_some()
    }

    pub(super) fn has_same_budget_regions(&self, regions: &[CellRange]) -> bool {
        self.budget_regions.as_ref() == regions
    }

    pub(super) fn with_terminal_error(
        &self,
        error: TableDataError,
        revisions: DataRevisions,
    ) -> Arc<Self> {
        Arc::new(Self {
            row_count: self.row_count,
            revisions,
            data_generation: self.data_generation,
            shape: self.shape,
            committed: self.committed.clone(),
            state: self.state.clone(),
            budget_regions: Arc::clone(&self.budget_regions),
            budget_rows: Arc::clone(&self.budget_rows),
            budget_points: self.budget_points.clone(),
            budget_error: self.budget_error.clone(),
            terminal_error: Some(error),
            #[cfg(feature = "test-introspection")]
            lookup_operations: Arc::clone(&self.lookup_operations),
        })
    }

    pub(super) fn with_revisions(&self, revisions: DataRevisions) -> Arc<Self> {
        self.with_state_generation_and_revisions(
            self.state.clone(),
            self.data_generation,
            revisions,
        )
    }

    fn with_state_generation_and_revisions(
        &self,
        state: SnapshotState<CellInput, RowKey, ColumnKey>,
        data_generation: u64,
        revisions: DataRevisions,
    ) -> Arc<Self> {
        Arc::new(Self {
            row_count: self.row_count,
            revisions,
            data_generation,
            shape: self.shape,
            committed: self.committed.clone(),
            state,
            budget_regions: Arc::clone(&self.budget_regions),
            budget_rows: Arc::clone(&self.budget_rows),
            budget_points: self.budget_points.clone(),
            budget_error: self.budget_error.clone(),
            terminal_error: self.terminal_error.clone(),
            #[cfg(feature = "test-introspection")]
            lookup_operations: Arc::clone(&self.lookup_operations),
        })
    }
}

fn upsert_active_cell<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    state: &mut SnapshotState<CellInput, RowKey, ColumnKey>,
    projection: Arc<ActiveProjection<ColumnKey>>,
    display: TableIndex,
    stable: &ColumnKey,
) {
    let key = &projection.key;
    let cell_key = ActiveCellKey {
        data_generation: key.data_generation,
        row_tile: key.coordinate.row_tile,
        column_tile: key.coordinate.column_tile,
    };
    if state.active_cells.get(&cell_key).is_none() {
        state.active_cells.insert_mut(
            cell_key,
            Arc::new(ActiveCellTile {
                displays: hash_map(),
            }),
        );
    }
    let tile = Arc::make_mut(
        state
            .active_cells
            .get_mut(&cell_key)
            .expect("active cell tile was initialized"),
    );
    if tile.displays.get(&display).is_none() {
        tile.displays.insert_mut(display, hash_map());
    }
    let stable_columns = tile
        .displays
        .get_mut(&display)
        .expect("active display bucket was initialized");
    if stable_columns.get(stable).is_none() {
        stable_columns.insert_mut(
            stable.clone(),
            Arc::new(ActiveCellBucket {
                claims: ActiveClaimSet::new(),
            }),
        );
    }
    let bucket = Arc::make_mut(
        stable_columns
            .get_mut(stable)
            .expect("active stable-column bucket was initialized"),
    );
    bucket.claims.upsert(projection);
}

fn upsert_active_row<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    state: &mut SnapshotState<CellInput, RowKey, ColumnKey>,
    projection: Arc<ActiveProjection<ColumnKey>>,
) {
    let key = &projection.key;
    let row_key = RowLookupKey {
        data_generation: key.data_generation,
        row_tile: key.coordinate.row_tile,
    };
    if state.active_rows.get(&row_key).is_none() {
        state.active_rows.insert_mut(
            row_key,
            Arc::new(ActiveRowBucket {
                claims: ActiveClaimSet::new(),
            }),
        );
    }
    let bucket = Arc::make_mut(
        state
            .active_rows
            .get_mut(&row_key)
            .expect("active row bucket was initialized"),
    );
    bucket.claims.upsert(projection);
}

fn remove_active_cell<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    state: &mut SnapshotState<CellInput, RowKey, ColumnKey>,
    key: &TileCacheKey<ColumnKey>,
    display: TableIndex,
    stable: &ColumnKey,
) {
    let cell_key = ActiveCellKey {
        data_generation: key.data_generation,
        row_tile: key.coordinate.row_tile,
        column_tile: key.coordinate.column_tile,
    };
    let Some(tile) = state.active_cells.get_mut(&cell_key) else {
        return;
    };
    let tile = Arc::make_mut(tile);
    let Some(stable_columns) = tile.displays.get_mut(&display) else {
        return;
    };
    let Some(bucket) = stable_columns.get_mut(stable) else {
        return;
    };
    let bucket = Arc::make_mut(bucket);
    if !bucket.claims.remove(key) {
        return;
    }
    if bucket.claims.is_empty() {
        stable_columns.remove_mut(stable);
    }
    if stable_columns.is_empty() {
        tile.displays.remove_mut(&display);
    }
    if tile.displays.is_empty() {
        state.active_cells.remove_mut(&cell_key);
    }
}

fn remove_active_row<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    state: &mut SnapshotState<CellInput, RowKey, ColumnKey>,
    key: &TileCacheKey<ColumnKey>,
) {
    let row_key = RowLookupKey {
        data_generation: key.data_generation,
        row_tile: key.coordinate.row_tile,
    };
    let Some(bucket) = state.active_rows.get_mut(&row_key) else {
        return;
    };
    let bucket = Arc::make_mut(bucket);
    if !bucket.claims.remove(key) {
        return;
    }
    if bucket.claims.is_empty() {
        state.active_rows.remove_mut(&row_key);
    }
}

fn active_cell_lookup<ColumnKey: TableKey>(
    state: &SnapshotState<impl Sized, impl TableKey, ColumnKey>,
    shape: TileShape,
    data_generation: u64,
    row_tile: u64,
    display_column: TableIndex,
    column: &ColumnKey,
    mut note_operation: impl FnMut(),
) -> ActiveLookup {
    let cell_key = ActiveCellKey {
        data_generation,
        row_tile,
        column_tile: display_column.get() / u64::from(shape.columns),
    };
    note_operation();
    let Some(tile) = state.active_cells.get(&cell_key) else {
        return ActiveLookup::Inactive;
    };
    note_operation();
    let Some(stable) = tile.displays.get(&display_column) else {
        return ActiveLookup::Absent;
    };
    note_operation();
    stable.get(column).map_or(ActiveLookup::Absent, |bucket| {
        bucket.claims.resolved.clone()
    })
}

fn compare_row_payloads<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    left: &TilePayload<CellInput, RowKey, ColumnKey>,
    left_row: usize,
    right: &TilePayload<CellInput, RowKey, ColumnKey>,
    right_block_offset: usize,
    block_start: u64,
    exposure_generation: u64,
) -> CompareOrdering {
    let right_row = block_start
        .checked_add(right_block_offset as u64)
        .and_then(|absolute| absolute.checked_sub(right.rows.start().get()))
        .and_then(|offset| usize::try_from(offset).ok())
        .expect("resolved row owner covers the selected row block offset");
    state_rank(
        left.row_keys
            .get(left_row)
            .expect("validated row candidate offset exists"),
        left.key.data_generation < exposure_generation,
    )
    .cmp(&state_rank(
        right
            .row_keys
            .get(right_row)
            .expect("resolved row owner offset exists"),
        right.key.data_generation < exposure_generation,
    ))
    .then_with(|| compare_payload_owners(left, right))
}

#[allow(clippy::too_many_arguments)]
fn compare_cell_payloads<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    left: &TilePayload<CellInput, RowKey, ColumnKey>,
    left_row: usize,
    left_column: usize,
    right: &TilePayload<CellInput, RowKey, ColumnKey>,
    right_block_offset: usize,
    right_column: usize,
    block_start: u64,
    exposure_generation: u64,
) -> CompareOrdering {
    let right_row = block_start
        .checked_add(right_block_offset as u64)
        .and_then(|absolute| absolute.checked_sub(right.rows.start().get()))
        .and_then(|offset| usize::try_from(offset).ok())
        .expect("resolved cell owner covers the selected row block offset");
    let left_index = left_row
        .checked_mul(left.columns.len())
        .and_then(|index| index.checked_add(left_column))
        .expect("validated candidate cell index fits usize");
    let right_index = right_row
        .checked_mul(right.columns.len())
        .and_then(|index| index.checked_add(right_column))
        .expect("resolved owner cell index fits usize");
    state_rank(
        left.cells
            .get(left_index)
            .expect("validated candidate cell offset exists"),
        left.key.data_generation < exposure_generation,
    )
    .cmp(&state_rank(
        right
            .cells
            .get(right_index)
            .expect("resolved owner cell offset exists"),
        right.key.data_generation < exposure_generation,
    ))
    .then_with(|| compare_payload_owners(left, right))
}

fn compare_payload_owners<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    left: &TilePayload<CellInput, RowKey, ColumnKey>,
    right: &TilePayload<CellInput, RowKey, ColumnKey>,
) -> CompareOrdering {
    (
        Reverse(left.key.data_generation),
        left.key.coordinate.row_tile,
        left.key.coordinate.column_tile,
        left.key.columns.fingerprint_for_order(),
        left.attempt_generation,
    )
        .cmp(&(
            Reverse(right.key.data_generation),
            right.key.coordinate.row_tile,
            right.key.coordinate.column_tile,
            right.key.columns.fingerprint_for_order(),
            right.attempt_generation,
        ))
}

const fn state_rank<T>(state: &TableLoadState<T>, stale_wrapper: bool) -> u8 {
    match state {
        TableLoadState::Ready(_) if !stale_wrapper => 0,
        TableLoadState::Ready(_) | TableLoadState::Stale(_) => 1,
        TableLoadState::Empty => 2,
        TableLoadState::Loading => 3,
        TableLoadState::Error(_) => 4,
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum MaterialDiffPhase {
    #[default]
    SelectKey,
    Rows,
    RowEntry,
    RowActive,
    SelectColumn,
    CellEntry,
    CellActive,
}

#[derive(Default)]
pub(super) struct MaterialDiffCursor {
    phase: MaterialDiffPhase,
    key: usize,
    column: usize,
    row: usize,
}

pub(super) enum MaterialDiffProgress {
    Pending,
    Different,
    Complete,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> TiledSnapshot<CellInput, RowKey, ColumnKey> {
    /// The phase machine compares one public row/cell source at a time while
    /// preserving the material-identity constant-time fast path.
    #[allow(clippy::too_many_lines)]
    pub(super) fn advance_material_diff(
        &self,
        other: &Self,
        keys: &[TileCacheKey<ColumnKey>],
        cursor: &mut MaterialDiffCursor,
    ) -> MaterialDiffProgress {
        if Arc::ptr_eq(
            &self.state.material_identity,
            &other.state.material_identity,
        ) {
            return MaterialDiffProgress::Complete;
        }
        let Some(key) = keys.get(cursor.key) else {
            return MaterialDiffProgress::Complete;
        };
        let row_tile = key.coordinate.row_tile;
        let left = self.state.resolved.get(&row_tile);
        let right = other.state.resolved.get(&row_tile);
        let lookup = RowLookupKey {
            data_generation: key.data_generation,
            row_tile,
        };
        match cursor.phase {
            MaterialDiffPhase::SelectKey => {
                cursor.phase = MaterialDiffPhase::Rows;
            }
            MaterialDiffPhase::Rows => match (left, right) {
                (None, None) => cursor.phase = MaterialDiffPhase::RowActive,
                (Some(left), Some(right))
                    if left.row_start == right.row_start && left.rows.len() == right.rows.len() =>
                {
                    cursor.row = 0;
                    cursor.phase = MaterialDiffPhase::RowEntry;
                }
                _ => return MaterialDiffProgress::Different,
            },
            MaterialDiffPhase::RowEntry => {
                let left = left.expect("row-entry comparison has a left row tile");
                let right = right.expect("row-entry comparison has a right row tile");
                if cursor.row >= left.rows.len() || cursor.row >= right.rows.len() {
                    cursor.phase = MaterialDiffPhase::RowActive;
                    return MaterialDiffProgress::Pending;
                }
                let left_source = resolve_row_source(left, cursor.row);
                let right_source = resolve_row_source(right, cursor.row);
                cursor.row += 1;
                if !same_row_source(
                    left_source,
                    right_source,
                    left.exposure_generation < self.data_generation,
                    right.exposure_generation < other.data_generation,
                ) {
                    return MaterialDiffProgress::Different;
                }
            }
            MaterialDiffPhase::RowActive => {
                let left_active = active_row_state(&self.state, lookup);
                let right_active = active_row_state(&other.state, lookup);
                let same = if left.is_some() || right.is_some() {
                    left_active == right_active
                } else {
                    same_public_active_without_payload(&left_active, &right_active)
                };
                if !same {
                    return MaterialDiffProgress::Different;
                }
                cursor.column = 0;
                cursor.phase = MaterialDiffPhase::SelectColumn;
            }
            MaterialDiffPhase::SelectColumn => {
                if cursor.column >= key.columns.len() {
                    cursor.key += 1;
                    cursor.phase = MaterialDiffPhase::SelectKey;
                    return MaterialDiffProgress::Pending;
                }
                let (display_column, column) = &key.columns[cursor.column];
                let left_sources = resolved_column(left, *display_column, column);
                let right_sources = resolved_column(right, *display_column, column);
                match (left_sources, right_sources) {
                    (None, None) => cursor.phase = MaterialDiffPhase::CellActive,
                    (Some(left), Some(right)) if left.rows.len() == right.rows.len() => {
                        cursor.row = 0;
                        cursor.phase = MaterialDiffPhase::CellEntry;
                    }
                    _ => return MaterialDiffProgress::Different,
                }
            }
            MaterialDiffPhase::CellEntry => {
                let (display_column, column) = &key.columns[cursor.column];
                let left_sources = resolved_column(left, *display_column, column)
                    .expect("cell-entry comparison has a left column");
                let right_sources = resolved_column(right, *display_column, column)
                    .expect("cell-entry comparison has a right column");
                if cursor.row >= left_sources.rows.len() || cursor.row >= right_sources.rows.len() {
                    cursor.phase = MaterialDiffPhase::CellActive;
                    return MaterialDiffProgress::Pending;
                }
                let left_source =
                    left.and_then(|tile| resolve_cell_source(tile, left_sources, cursor.row));
                let right_source =
                    right.and_then(|tile| resolve_cell_source(tile, right_sources, cursor.row));
                cursor.row += 1;
                if !same_cell_source(
                    left_source,
                    right_source,
                    left.map_or(self.data_generation, |tile| tile.exposure_generation)
                        < self.data_generation,
                    right.map_or(other.data_generation, |tile| tile.exposure_generation)
                        < other.data_generation,
                ) {
                    return MaterialDiffProgress::Different;
                }
            }
            MaterialDiffPhase::CellActive => {
                let (display_column, column) = &key.columns[cursor.column];
                let left_sources = resolved_column(left, *display_column, column);
                let right_sources = resolved_column(right, *display_column, column);
                let left_active = active_cell_lookup(
                    &self.state,
                    self.shape,
                    key.data_generation,
                    row_tile,
                    *display_column,
                    column,
                    || {},
                );
                let right_active = active_cell_lookup(
                    &other.state,
                    other.shape,
                    key.data_generation,
                    row_tile,
                    *display_column,
                    column,
                    || {},
                );
                let same = if left_sources.is_some() || right_sources.is_some() {
                    left_active == right_active
                } else {
                    same_public_active_without_payload(&left_active, &right_active)
                };
                if !same {
                    return MaterialDiffProgress::Different;
                }
                cursor.column += 1;
                cursor.phase = MaterialDiffPhase::SelectColumn;
            }
        }
        MaterialDiffProgress::Pending
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn lookup_probe_count_for_test(&self) -> u64 {
        self.lookup_operations.load(Ordering::Relaxed)
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn budget_error_region_count_for_test(&self) -> usize {
        self.budget_points.region_count
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn transient_error_entry_count_for_test(&self) -> usize {
        self.state
            .active_cells
            .values()
            .flat_map(|tile| tile.displays.values())
            .flat_map(|stable| stable.values())
            .map(|bucket| bucket.claims.errors.size())
            .sum()
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn active_cell_bucket_count_for_test(&self) -> usize {
        self.state
            .active_cells
            .values()
            .flat_map(|tile| tile.displays.values())
            .map(PersistentHashMap::size)
            .sum()
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn active_claim_count_for_test(&self) -> usize {
        let cells = self
            .state
            .active_cells
            .values()
            .flat_map(|tile| tile.displays.values())
            .flat_map(|stable| stable.values())
            .map(|bucket| bucket.claims.projections.size())
            .sum::<usize>();
        let rows = self
            .state
            .active_rows
            .values()
            .map(|bucket| bucket.claims.projections.size())
            .sum::<usize>();
        cells + rows
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn secondary_index_entries_for_test(&self) -> usize {
        self.resolved_selector_slots_for_test()
            .checked_add(self.resolved_owner_entries_for_test())
            .expect("cache-bounded resolved entry count cannot overflow")
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn resolved_selector_slots_for_test(&self) -> usize {
        self.state
            .resolved
            .values()
            .map(|row_tile| {
                let cells = row_tile
                    .columns
                    .values()
                    .flat_map(|stable_columns| stable_columns.values())
                    .map(|column| column.rows.len())
                    .sum::<usize>();
                row_tile.rows.len() + cells
            })
            .sum()
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn resolved_owner_entries_for_test(&self) -> usize {
        self.state
            .resolved
            .values()
            .map(|row_tile| row_tile.payloads.len() + row_tile.cell_owners.len())
            .sum()
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn resolved_structural_bytes_for_test(&self) -> usize {
        let selector_bytes = self
            .resolved_selector_slots_for_test()
            .checked_mul(std::mem::size_of::<Option<NonZeroUsize>>())
            .expect("cache-bounded resolved selector bytes cannot overflow");
        let owner_bytes = self
            .state
            .resolved
            .values()
            .map(|row_tile| {
                let payloads = row_tile
                    .payloads
                    .len()
                    .checked_mul(std::mem::size_of::<Arc<()>>())
                    .expect("cache-bounded payload-owner bytes cannot overflow");
                let cells = row_tile
                    .cell_owners
                    .len()
                    .checked_mul(std::mem::size_of::<ResolvedCellOwner>())
                    .expect("cache-bounded cell-owner bytes cannot overflow");
                payloads + cells
            })
            .sum::<usize>();
        selector_bytes
            .checked_add(owner_bytes)
            .expect("cache-bounded resolved structural bytes cannot overflow")
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn cached_projected_columns_for_test(&self) -> usize {
        self.state
            .tiles
            .values()
            .map(|payload| payload.key.columns.len())
            .sum()
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn retained_projection_keys_for_test(&self) -> usize {
        self.state
            .tiles
            .values()
            .map(|payload| payload.key.columns.retained_backing_len_for_test())
            .sum()
    }

    #[cfg(feature = "test-introspection")]
    pub(super) fn cached_row_blocks_for_test(&self) -> usize {
        self.state.row_payloads.size()
    }

    pub(super) const fn retained_declared_payload_bytes(&self) -> usize {
        self.state.tile_bytes
    }

    fn note_lookup_operation(&self) {
        #[cfg(feature = "test-introspection")]
        self.lookup_operations.fetch_add(1, Ordering::Relaxed);
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    TableDataSnapshot<CellInput, RowKey, ColumnKey> for TiledSnapshot<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
{
    fn revisions(&self) -> DataRevisions {
        self.revisions
    }

    fn demand_generation(&self) -> u64 {
        self.data_generation
    }

    fn row_count(&self) -> TableIndex {
        self.row_count
    }

    fn row_key(&self, row: TableIndex) -> TableLoadState<RowKey> {
        if row >= self.row_count {
            return TableLoadState::Empty;
        }
        if let Some(error) = &self.terminal_error {
            return TableLoadState::Error(error.clone());
        }
        let lookup = RowLookupKey {
            data_generation: self.data_generation,
            row_tile: row.get() / u64::from(self.shape.rows),
        };
        let resolved = self.state.resolved.get(&lookup.row_tile);
        let generation_stale =
            resolved.is_some_and(|tile| tile.exposure_generation < self.data_generation);
        let source = resolved.and_then(|row_tile| {
            row.get()
                .checked_sub(row_tile.row_start)
                .and_then(|offset| usize::try_from(offset).ok())
                .and_then(|offset| resolve_row_source(row_tile, offset))
        });
        if let Some(source) = source {
            let state = source
                .payload
                .row_keys
                .get(source.row_offset)
                .cloned()
                .unwrap_or(TableLoadState::Loading);
            let state = if source.stale_wrapper || generation_stale {
                stale_owned_state(state)
            } else {
                state
            };
            if matches!(
                state,
                TableLoadState::Ready(_) | TableLoadState::Stale(_) | TableLoadState::Empty
            ) {
                return state;
            }
            match active_row_state(&self.state, lookup) {
                ActiveLookup::Loading => return TableLoadState::Loading,
                ActiveLookup::Settled => return state,
                ActiveLookup::Error(error) => return TableLoadState::Error(error),
                ActiveLookup::Inactive | ActiveLookup::Absent => return state,
            }
        }
        match active_row_state(&self.state, lookup) {
            ActiveLookup::Loading => return TableLoadState::Loading,
            ActiveLookup::Error(error) => return TableLoadState::Error(error),
            ActiveLookup::Inactive | ActiveLookup::Absent | ActiveLookup::Settled => {}
        }
        if row_in_ranges(&self.budget_rows, row)
            && let Some(error) = &self.budget_error
        {
            return TableLoadState::Error(error.clone());
        }
        TableLoadState::Loading
    }

    fn cell(
        &self,
        row: TableIndex,
        display_column: TableIndex,
        column: &ColumnKey,
    ) -> TableLoadState<&CellInput> {
        if row >= self.row_count {
            return TableLoadState::Empty;
        }
        if let Some(error) = &self.terminal_error {
            return TableLoadState::Error(error.clone());
        }
        let row_tile = row.get() / u64::from(self.shape.rows);
        let resolved = self.state.resolved.get(&row_tile);
        let active = active_cell_lookup(
            &self.state,
            self.shape,
            self.data_generation,
            row_tile,
            display_column,
            column,
            || self.note_lookup_operation(),
        );
        let generation_stale =
            resolved.is_some_and(|tile| tile.exposure_generation < self.data_generation);
        let source = resolved.and_then(|row_tile| {
            let offset = row
                .get()
                .checked_sub(row_tile.row_start)
                .and_then(|offset| usize::try_from(offset).ok())?;
            let resolved_column = row_tile.columns.get(&display_column)?.get(column)?;
            resolve_cell_source(row_tile, resolved_column, offset)
        });
        if let Some(source) = source.as_ref()
            && (generation_stale || !matches!(active, ActiveLookup::Absent))
        {
            let mut state = borrowed_cell_state(source);
            if generation_stale {
                state = stale_borrowed_state(state);
            }
            if matches!(
                state,
                TableLoadState::Ready(_) | TableLoadState::Stale(_) | TableLoadState::Empty
            ) {
                return state;
            }
            match active.clone() {
                ActiveLookup::Loading => return TableLoadState::Loading,
                ActiveLookup::Settled => return state,
                ActiveLookup::Error(error) => return TableLoadState::Error(error),
                ActiveLookup::Inactive | ActiveLookup::Absent => return state,
            }
        }
        match active {
            ActiveLookup::Loading => return TableLoadState::Loading,
            ActiveLookup::Error(error) => return TableLoadState::Error(error),
            ActiveLookup::Inactive | ActiveLookup::Absent | ActiveLookup::Settled => {}
        }
        if self.budget_points.contains(row, display_column)
            && let Some(error) = &self.budget_error
        {
            return TableLoadState::Error(error.clone());
        }
        TableLoadState::Loading
    }

    fn committed_state(&self) -> &CommittedDataState<ColumnKey> {
        &self.committed
    }
}

fn same_public_active_without_payload(left: &ActiveLookup, right: &ActiveLookup) -> bool {
    match (left, right) {
        (
            ActiveLookup::Inactive
            | ActiveLookup::Absent
            | ActiveLookup::Loading
            | ActiveLookup::Settled,
            ActiveLookup::Inactive
            | ActiveLookup::Absent
            | ActiveLookup::Loading
            | ActiveLookup::Settled,
        ) => true,
        _ => left == right,
    }
}

fn active_row_state<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    state: &SnapshotState<CellInput, RowKey, ColumnKey>,
    lookup: RowLookupKey,
) -> ActiveLookup {
    state
        .active_rows
        .get(&lookup)
        .map_or(ActiveLookup::Inactive, |bucket| {
            bucket.claims.resolved.clone()
        })
}

struct ResolvedRowRef<'a, CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    payload: &'a Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    row_offset: usize,
    stale_wrapper: bool,
}

struct ResolvedCellRef<'a, CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    payload: &'a Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    cell_index: usize,
    stale_wrapper: bool,
}

fn borrowed_cell_state<'a, CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    source: &ResolvedCellRef<'a, CellInput, RowKey, ColumnKey>,
) -> TableLoadState<&'a CellInput> {
    let state = match source.payload.cells.get(source.cell_index) {
        Some(TableLoadState::Loading) => TableLoadState::Loading,
        Some(TableLoadState::Ready(value)) => TableLoadState::Ready(value),
        Some(TableLoadState::Stale(value)) => TableLoadState::Stale(value),
        Some(TableLoadState::Empty) => TableLoadState::Empty,
        Some(TableLoadState::Error(error)) => TableLoadState::Error(error.clone()),
        None => TableLoadState::Error(TableDataError::invalid(
            "cached tile row-major index is out of bounds",
        )),
    };
    if source.stale_wrapper {
        stale_borrowed_state(state)
    } else {
        state
    }
}

fn resolved_column<'a, CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    row_tile: Option<&'a Arc<ResolvedRowTile<CellInput, RowKey, ColumnKey>>>,
    display_column: TableIndex,
    column: &ColumnKey,
) -> Option<&'a ResolvedColumn> {
    row_tile
        .and_then(|row_tile| row_tile.columns.get(&display_column))
        .and_then(|stable| stable.get(column))
}

fn same_row_source<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    left: Option<ResolvedRowRef<'_, CellInput, RowKey, ColumnKey>>,
    right: Option<ResolvedRowRef<'_, CellInput, RowKey, ColumnKey>>,
    left_snapshot_stale: bool,
    right_snapshot_stale: bool,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            Arc::ptr_eq(left.payload, right.payload)
                && left.row_offset == right.row_offset
                && (left.stale_wrapper || left_snapshot_stale)
                    == (right.stale_wrapper || right_snapshot_stale)
        }
        _ => false,
    }
}

fn same_cell_source<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    left: Option<ResolvedCellRef<'_, CellInput, RowKey, ColumnKey>>,
    right: Option<ResolvedCellRef<'_, CellInput, RowKey, ColumnKey>>,
    left_snapshot_stale: bool,
    right_snapshot_stale: bool,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            Arc::ptr_eq(left.payload, right.payload)
                && left.cell_index == right.cell_index
                && (left.stale_wrapper || left_snapshot_stale)
                    == (right.stale_wrapper || right_snapshot_stale)
        }
        _ => false,
    }
}

fn resolve_row_source<CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    tile: &ResolvedRowTile<CellInput, RowKey, ColumnKey>,
    block_offset: usize,
) -> Option<ResolvedRowRef<'_, CellInput, RowKey, ColumnKey>> {
    let selector = tile.rows.get(block_offset).copied().flatten()?;
    let payload = tile.payloads.get(selector.get() - 1)?;
    let row_offset = tile
        .row_start
        .checked_add(block_offset as u64)?
        .checked_sub(payload.rows.start().get())
        .and_then(|offset| usize::try_from(offset).ok())?;
    Some(ResolvedRowRef {
        payload,
        row_offset,
        stale_wrapper: payload.key.data_generation < tile.exposure_generation,
    })
}

fn resolve_cell_source<'a, CellInput, RowKey: TableKey, ColumnKey: TableKey>(
    tile: &'a ResolvedRowTile<CellInput, RowKey, ColumnKey>,
    column: &'a ResolvedColumn,
    block_offset: usize,
) -> Option<ResolvedCellRef<'a, CellInput, RowKey, ColumnKey>> {
    let selector = column.rows.get(block_offset).copied().flatten()?;
    let owner = tile.cell_owners.get(selector.get() - 1)?;
    let payload = tile.payloads.get(owner.payload.get() - 1)?;
    let row_offset = tile
        .row_start
        .checked_add(block_offset as u64)?
        .checked_sub(payload.rows.start().get())
        .and_then(|offset| usize::try_from(offset).ok())?;
    let cell_index = row_offset
        .checked_mul(payload.columns.len())?
        .checked_add(owner.column_offset)?;
    Some(ResolvedCellRef {
        payload,
        cell_index,
        stale_wrapper: payload.key.data_generation < tile.exposure_generation,
    })
}

fn stale_owned_state<T>(state: TableLoadState<T>) -> TableLoadState<T> {
    match state {
        TableLoadState::Ready(value) | TableLoadState::Stale(value) => TableLoadState::Stale(value),
        TableLoadState::Loading => TableLoadState::Loading,
        TableLoadState::Empty => TableLoadState::Empty,
        TableLoadState::Error(error) => TableLoadState::Error(error),
    }
}

fn stale_borrowed_state<T>(state: TableLoadState<&T>) -> TableLoadState<&T> {
    match state {
        TableLoadState::Ready(value) | TableLoadState::Stale(value) => TableLoadState::Stale(value),
        TableLoadState::Loading => TableLoadState::Loading,
        TableLoadState::Empty => TableLoadState::Empty,
        TableLoadState::Error(error) => TableLoadState::Error(error),
    }
}

fn row_in_ranges(ranges: &[AxisRange], row: TableIndex) -> bool {
    let candidate = ranges.partition_point(|range| range.start() <= row);
    candidate > 0 && ranges[candidate - 1].contains(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::tiled::{TileCoordinate, request::ProjectedColumns};

    fn payload(attempt: u64, columns: &[(TableIndex, u64)]) -> Arc<TilePayload<String, u64, u64>> {
        let projected: ProjectedColumns<u64> = Arc::<[(TableIndex, u64)]>::from(columns).into();
        Arc::new(TilePayload {
            key: TileCacheKey {
                data_generation: 1,
                coordinate: TileCoordinate::new(0, 0),
                columns: projected,
            },
            attempt_generation: attempt,
            rows: AxisRange::from_u64(0, 4).unwrap(),
            row_keys: (0..4)
                .map(|row| TableLoadState::Ready(1_000 + row))
                .collect::<Vec<_>>()
                .into(),
            columns: columns
                .iter()
                .map(|(_, stable)| *stable)
                .collect::<Vec<_>>()
                .into(),
            cells: (0..4 * columns.len())
                .map(|cell| TableLoadState::Ready(cell.to_string()))
                .collect::<Vec<_>>()
                .into(),
            declared_payload_bytes: 1,
        })
    }

    #[test]
    fn material_diff_short_circuits_an_unchanged_persistent_root() {
        let revisions = DataRevisions::default();
        let base = TiledSnapshot::<String, u64, u64>::empty(
            TableIndex::new(4),
            revisions,
            1,
            TileShape::new(4, 2).unwrap(),
        );
        let candidate = base.transaction().finish_rebuilt(revisions);
        let keys = [payload(1, &[(TableIndex::ZERO, 10)]).key.clone()];
        let mut cursor = MaterialDiffCursor::default();

        assert!(matches!(
            base.advance_material_diff(&candidate, &keys, &mut cursor),
            MaterialDiffProgress::Complete
        ));
        assert!(cursor.phase == MaterialDiffPhase::SelectKey);
        assert_eq!(cursor.key, 0);
    }

    #[test]
    fn budget_index_build_is_incremental_and_exact() {
        let regions = Arc::new(vec![
            CellRange::new(
                AxisRange::from_u64(0, 8).unwrap(),
                AxisRange::from_u64(4, 7).unwrap(),
            ),
            CellRange::new(
                AxisRange::from_u64(2, 6).unwrap(),
                AxisRange::from_u64(1, 3).unwrap(),
            ),
            CellRange::new(
                AxisRange::from_u64(10, 12).unwrap(),
                AxisRange::from_u64(9, 11).unwrap(),
            ),
        ]);
        let mut cursor = BudgetIndexBuildCursor::new(Arc::clone(&regions));
        let mut steps = 0;
        while !cursor.advance() {
            steps += 1;
        }
        let built = cursor.finish();

        assert!(steps > regions.len());
        assert_eq!(built.regions, regions);
        assert_eq!(
            built.rows.as_slice(),
            &[
                AxisRange::from_u64(0, 8).unwrap(),
                AxisRange::from_u64(10, 12).unwrap(),
            ]
        );
        assert!(
            built
                .points
                .contains(TableIndex::new(3), TableIndex::new(2))
        );
        assert!(
            built
                .points
                .contains(TableIndex::new(7), TableIndex::new(6))
        );
        assert!(
            built
                .points
                .contains(TableIndex::new(11), TableIndex::new(10))
        );
        assert!(
            !built
                .points
                .contains(TableIndex::new(8), TableIndex::new(6))
        );
        assert!(
            !built
                .points
                .contains(TableIndex::new(3), TableIndex::new(3))
        );
    }

    #[test]
    fn rebuild_scratch_capacity_never_exceeds_the_reserved_candidate_copy() {
        let mut state = SnapshotState::<String, u64, u64>::default();
        let mut row_payloads = ordered_map();
        row_payloads.insert_mut(
            1,
            payload(1, &[(TableIndex::ZERO, 10), (TableIndex::new(1), 11)]),
        );
        row_payloads.insert_mut(
            2,
            payload(2, &[(TableIndex::ZERO, 20), (TableIndex::new(1), 11)]),
        );
        state.row_payloads.insert_mut(0, row_payloads);
        let mut cursor = RowRebuildCursor::new(
            &state,
            TableIndex::new(4),
            TileShape::new(4, 2).unwrap(),
            1,
            0,
        );
        let authorized = cursor.authorized_live_structural_bytes_for_test();
        loop {
            assert!(cursor.scratch_capacity_bytes_for_test() <= authorized);
            if cursor.advance(&mut state) {
                break;
            }
        }
        let resolved = state.resolved.get(&0).expect("row tile was rebuilt");
        let actual = resolved
            .rows
            .len()
            .checked_mul(std::mem::size_of::<Option<NonZeroUsize>>())
            .and_then(|bytes| {
                resolved
                    .columns
                    .values()
                    .flat_map(|columns| columns.values())
                    .map(|column| column.rows.len())
                    .sum::<usize>()
                    .checked_mul(std::mem::size_of::<Option<NonZeroUsize>>())
                    .and_then(|cells| bytes.checked_add(cells))
            })
            .and_then(|bytes| {
                resolved
                    .payloads
                    .len()
                    .checked_mul(std::mem::size_of::<Arc<()>>())
                    .and_then(|owners| bytes.checked_add(owners))
            })
            .and_then(|bytes| {
                resolved
                    .cell_owners
                    .len()
                    .checked_mul(std::mem::size_of::<ResolvedCellOwner>())
                    .and_then(|owners| bytes.checked_add(owners))
            })
            .unwrap();
        assert!(actual <= authorized);
    }
}
