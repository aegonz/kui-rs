use std::future::Future;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, Range};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use kui::composites::{AxisRange, CellRange, TableIndex};
use rustc_hash::{FxHashMap, FxHasher};
use tokio_util::sync::CancellationToken;

use super::persistent::PersistentHashMap;
use super::snapshot::TilePayload;
use super::{TileCoordinate, TileShape};
use crate::source::{
    DemandPriority, TableDataError, TableErrorKind, TableKey, TableLoadState, TableViewportDemand,
};

pub type TileLoadFuture<CellInput, RowKey, ColumnKey> = Pin<
    Box<
        dyn Future<Output = Result<Vec<LoadedTile<CellInput, RowKey, ColumnKey>>, TableDataError>>
            + Send
            + 'static,
    >,
>;

pub trait TableTileLoader<CellInput, RowKey: TableKey, ColumnKey: TableKey>: Send + Sync {
    fn load(
        &self,
        request: TileRequestBatch<ColumnKey>,
        cancellation: CancellationToken,
    ) -> TileLoadFuture<CellInput, RowKey, ColumnKey>;
}

#[derive(Clone)]
pub struct ProjectedColumns<ColumnKey> {
    storage: ProjectedColumnStorage<ColumnKey>,
    fingerprint: u64,
}

#[derive(Clone)]
enum ProjectedColumnStorage<ColumnKey> {
    Shared {
        backing: Arc<[(TableIndex, ColumnKey)]>,
        range: Range<usize>,
    },
    Owned(Arc<Vec<(TableIndex, ColumnKey)>>),
}

impl<ColumnKey: TableKey> ProjectedColumns<ColumnKey> {
    fn from_owned(columns: Vec<(TableIndex, ColumnKey)>, fingerprint: u64) -> Self {
        Self {
            storage: ProjectedColumnStorage::Owned(Arc::new(columns)),
            fingerprint,
        }
    }

    fn same_storage(&self, other: &Self) -> bool {
        match (&self.storage, &other.storage) {
            (
                ProjectedColumnStorage::Shared {
                    backing: left,
                    range: left_range,
                },
                ProjectedColumnStorage::Shared {
                    backing: right,
                    range: right_range,
                },
            ) => Arc::ptr_eq(left, right) && left_range == right_range,
            (ProjectedColumnStorage::Owned(left), ProjectedColumnStorage::Owned(right)) => {
                Arc::ptr_eq(left, right)
            }
            _ => false,
        }
    }

    pub(crate) const fn fingerprint_for_order(&self) -> u64 {
        self.fingerprint
    }

    #[cfg(feature = "test-introspection")]
    pub(crate) fn retained_backing_len_for_test(&self) -> usize {
        match &self.storage {
            ProjectedColumnStorage::Shared { backing, .. } => backing.len(),
            ProjectedColumnStorage::Owned(columns) => columns.len(),
        }
    }
}

impl<ColumnKey: TableKey> From<Arc<[(TableIndex, ColumnKey)]>> for ProjectedColumns<ColumnKey> {
    fn from(backing: Arc<[(TableIndex, ColumnKey)]>) -> Self {
        let mut hasher = FxHasher::default();
        for column in backing.iter() {
            column.hash(&mut hasher);
        }
        backing.len().hash(&mut hasher);
        let fingerprint = hasher.finish();
        let len = backing.len();
        Self {
            storage: ProjectedColumnStorage::Shared {
                backing,
                range: 0..len,
            },
            fingerprint,
        }
    }
}

impl<ColumnKey> Deref for ProjectedColumns<ColumnKey> {
    type Target = [(TableIndex, ColumnKey)];

    fn deref(&self) -> &Self::Target {
        match &self.storage {
            ProjectedColumnStorage::Shared { backing, range } => &backing[range.clone()],
            ProjectedColumnStorage::Owned(columns) => columns,
        }
    }
}

impl<ColumnKey> AsRef<[(TableIndex, ColumnKey)]> for ProjectedColumns<ColumnKey> {
    fn as_ref(&self) -> &[(TableIndex, ColumnKey)] {
        self
    }
}

impl<ColumnKey: TableKey> std::fmt::Debug for ProjectedColumns<ColumnKey> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_list().entries(self.iter()).finish()
    }
}

impl<ColumnKey: TableKey> PartialEq for ProjectedColumns<ColumnKey> {
    fn eq(&self, other: &Self) -> bool {
        self.same_storage(other)
            || (self.fingerprint == other.fingerprint
                && self.len() == other.len()
                && self.as_ref() == other.as_ref())
    }
}

impl<ColumnKey: TableKey> Eq for ProjectedColumns<ColumnKey> {}

impl<ColumnKey: TableKey> Hash for ProjectedColumns<ColumnKey> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.fingerprint.hash(state);
        self.len().hash(state);
    }
}

#[derive(Clone)]
pub struct TileCacheKey<ColumnKey> {
    pub data_generation: u64,
    pub coordinate: TileCoordinate,
    pub columns: ProjectedColumns<ColumnKey>,
}

impl<ColumnKey: TableKey> std::fmt::Debug for TileCacheKey<ColumnKey> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TileCacheKey")
            .field("data_generation", &self.data_generation)
            .field("coordinate", &self.coordinate)
            .field("columns", &self.columns)
            .finish()
    }
}

impl<ColumnKey: TableKey> PartialEq for TileCacheKey<ColumnKey> {
    fn eq(&self, other: &Self) -> bool {
        self.data_generation == other.data_generation
            && self.coordinate == other.coordinate
            && self.columns == other.columns
    }
}

impl<ColumnKey: TableKey> Eq for TileCacheKey<ColumnKey> {}

impl<ColumnKey: TableKey> Hash for TileCacheKey<ColumnKey> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.data_generation.hash(state);
        self.coordinate.hash(state);
        self.columns.hash(state);
    }
}

#[derive(Clone)]
pub struct TileRequest<ColumnKey> {
    pub demand_epoch: u64,
    pub attempt_generation: u64,
    pub key: TileCacheKey<ColumnKey>,
    pub priority: DemandPriority,
    pub rows: AxisRange,
}

impl<ColumnKey: TableKey> std::fmt::Debug for TileRequest<ColumnKey> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TileRequest")
            .field("demand_epoch", &self.demand_epoch)
            .field("attempt_generation", &self.attempt_generation)
            .field("key", &self.key)
            .field("priority", &self.priority)
            .field("rows", &self.rows)
            .finish()
    }
}

#[derive(Clone)]
pub struct TileRequestBatch<ColumnKey> {
    pub requests: Arc<Vec<TileRequest<ColumnKey>>>,
}

impl<ColumnKey: TableKey> std::fmt::Debug for TileRequestBatch<ColumnKey> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TileRequestBatch")
            .field("requests", &self.requests)
            .finish()
    }
}

pub struct LoadedTile<CellInput, RowKey, ColumnKey> {
    pub key: TileCacheKey<ColumnKey>,
    pub attempt_generation: u64,
    pub rows: AxisRange,
    pub row_keys: Arc<[TableLoadState<RowKey>]>,
    pub columns: Arc<[ColumnKey]>,
    /// Cell states in row-major order: `row_offset * columns.len() + column_offset`.
    pub cells: Arc<[TableLoadState<CellInput>]>,
    /// Conservative deep retained bytes owned by this tile's row keys,
    /// columns, cells, and values nested beneath them.
    ///
    /// Loaders must include owned backing allocations, not merely shallow Arc
    /// or collection headers. Storage shared across tiles may be counted once
    /// per tile (and therefore deliberately double-counted) to stay safe.
    pub declared_payload_bytes: usize,
}

pub type TableDelayFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

pub trait TableClock: Send + Sync {
    fn now(&self) -> Instant;

    fn delay_until(&self, deadline: Instant) -> TableDelayFuture;
}

pub trait JitterSource: Send + Sync {
    fn sample_unit(&self) -> f64;
}

#[derive(Clone)]
pub(super) struct PlannedRequest<ColumnKey> {
    pub(super) demand_epoch: u64,
    pub(super) key: TileCacheKey<ColumnKey>,
    pub(super) priority: DemandPriority,
    pub(super) rows: AxisRange,
    pub(super) lease_ordinal: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CursorStage {
    VisiblePreflight,
    DiscoverGroup,
    EmitRows,
    Complete,
}

struct GroupBuilder<ColumnKey> {
    column_tile: u64,
    end: usize,
    columns: Vec<(TableIndex, ColumnKey)>,
    hasher: FxHasher,
}

pub(super) struct PlanningChunk<ColumnKey> {
    pub(super) expanded: usize,
    pub(super) complete: bool,
    pub(super) requests: Vec<PlannedRequest<ColumnKey>>,
}

/// Worker-owned, resumable demand expansion.
///
/// The cursor retains at most the authorized desired-tile metadata. Advancing it
/// never awaits, so the worker can return to its mailbox after a bounded number
/// of coordinate visits without using a self-command or an ambient task.
pub(super) struct DemandPlanningCursor<ColumnKey> {
    demand: Arc<TableViewportDemand<ColumnKey>>,
    row_count: TableIndex,
    shape: TileShape,
    priority: DemandPriority,
    rectangles: Vec<TileRectangle>,
    stage: CursorStage,
    rectangle_index: usize,
    slice_ready: bool,
    column_index: usize,
    column_end: usize,
    preflight_group: Option<u64>,
    visible_required: u128,
    max_visible_tiles: usize,
    group_builder: Option<GroupBuilder<ColumnKey>>,
    projected_groups: FxHashMap<u64, ProjectedColumns<ColumnKey>>,
    pending_group: Option<(u64, ProjectedColumns<ColumnKey>)>,
    emit_row_tile: u64,
    projection_visits: Arc<AtomicU64>,
}

impl<ColumnKey: TableKey> DemandPlanningCursor<ColumnKey> {
    pub(super) fn new(
        demand: Arc<TableViewportDemand<ColumnKey>>,
        row_count: TableIndex,
        shape: TileShape,
        priority: DemandPriority,
        max_visible_tiles: usize,
        projection_visits: Arc<AtomicU64>,
    ) -> Result<Self, TableDataError> {
        let rectangles = clamp_row_rectangles(
            tier_tile_rectangles(&demand, priority, shape)?,
            row_count,
            shape,
        )?;
        Ok(Self {
            demand,
            row_count,
            shape,
            priority,
            rectangles,
            stage: if priority == DemandPriority::Visible {
                CursorStage::VisiblePreflight
            } else {
                CursorStage::DiscoverGroup
            },
            rectangle_index: 0,
            slice_ready: false,
            column_index: 0,
            column_end: 0,
            preflight_group: None,
            visible_required: 0,
            max_visible_tiles,
            group_builder: None,
            projected_groups: FxHashMap::default(),
            pending_group: None,
            emit_row_tile: 0,
            projection_visits,
        })
    }

    pub(super) fn advance(
        &mut self,
        limit: usize,
    ) -> Result<PlanningChunk<ColumnKey>, TableDataError> {
        let mut expanded = 0;
        let mut requests = Vec::with_capacity(limit.min(64));
        while expanded < limit && self.stage != CursorStage::Complete {
            if let Some(request) = self.advance_one()? {
                requests.push(request);
            }
            expanded += 1;
        }
        Ok(PlanningChunk {
            expanded,
            complete: self.stage == CursorStage::Complete,
            requests,
        })
    }

    /// Advance exactly one fuel-debited unit of projection work.
    fn advance_one(&mut self) -> Result<Option<PlannedRequest<ColumnKey>>, TableDataError> {
        match self.stage {
            CursorStage::VisiblePreflight => {
                self.advance_visible_preflight()?;
                Ok(None)
            }
            CursorStage::DiscoverGroup => {
                self.advance_group_discovery()?;
                Ok(None)
            }
            CursorStage::EmitRows => self.emit_one_row(),
            CursorStage::Complete => Err(TableDataError::invalid(
                "planning cursor is already complete",
            )),
        }
    }

    fn advance_visible_preflight(&mut self) -> Result<(), TableDataError> {
        if self.rectangle_index >= self.rectangles.len() {
            if self.visible_required > self.max_visible_tiles as u128 {
                return Err(TableDataError::new(
                    TableErrorKind::BudgetExceeded,
                    "visible tiled demand exceeds the hard tile budget",
                ));
            }
            self.reset_for_emission();
            return Ok(());
        }
        if !self.slice_ready {
            self.prepare_rectangle_slice();
            return Ok(());
        }
        if self.column_index < self.column_end {
            let column_tile = self.column_tile_at(self.column_index);
            if self
                .preflight_group
                .is_some_and(|current| current != column_tile)
            {
                self.preflight_group = None;
                self.add_visible_group()?;
                return Ok(());
            }
            self.column_index += 1;
            self.projection_visits.fetch_add(1, Ordering::Relaxed);
            if self.preflight_group.is_none() {
                self.preflight_group = Some(column_tile);
            }
            return Ok(());
        }
        if self.preflight_group.take().is_some() {
            self.add_visible_group()?;
            return Ok(());
        }
        self.advance_rectangle();
        Ok(())
    }

    fn add_visible_group(&mut self) -> Result<(), TableDataError> {
        let rectangle = self.rectangles[self.rectangle_index];
        let rows = rectangle.row_end - rectangle.row_start;
        self.visible_required = self.visible_required.checked_add(rows).ok_or_else(|| {
            TableDataError::new(
                TableErrorKind::BudgetExceeded,
                "projected visible tile count overflowed u128",
            )
        })?;
        if self.visible_required > self.max_visible_tiles as u128 {
            return Err(TableDataError::new(
                TableErrorKind::BudgetExceeded,
                "visible tiled demand exceeds the hard tile budget",
            ));
        }
        Ok(())
    }

    fn reset_for_emission(&mut self) {
        self.stage = CursorStage::DiscoverGroup;
        self.rectangle_index = 0;
        self.slice_ready = false;
        self.column_index = 0;
        self.column_end = 0;
        self.preflight_group = None;
    }

    fn advance_group_discovery(&mut self) -> Result<(), TableDataError> {
        if self.rectangle_index >= self.rectangles.len() {
            self.stage = CursorStage::Complete;
            return Ok(());
        }
        if !self.slice_ready {
            self.prepare_rectangle_slice();
            return Ok(());
        }
        if self.group_builder.is_none() {
            if self.column_index >= self.column_end {
                self.advance_rectangle();
                return Ok(());
            }
            let column_tile = self.column_tile_at(self.column_index);
            if let Some(columns) = self.projected_groups.get(&column_tile).cloned() {
                self.column_index = self.group_end_index(column_tile).min(self.column_end);
                self.pending_group = Some((column_tile, columns));
                self.emit_row_tile = u64::try_from(self.rectangles[self.rectangle_index].row_start)
                    .map_err(|_| TableDataError::invalid("tile row exceeds u64"))?;
                self.stage = CursorStage::EmitRows;
                return Ok(());
            }
            let end = self.group_end_index(column_tile).min(self.column_end);
            let mut columns = Vec::new();
            columns
                .try_reserve_exact(end - self.column_index)
                .map_err(|_| {
                    TableDataError::new(
                        TableErrorKind::BudgetExceeded,
                        "projected column group allocation exceeds available memory",
                    )
                })?;
            self.group_builder = Some(GroupBuilder {
                column_tile,
                end,
                columns,
                hasher: FxHasher::default(),
            });
            return Ok(());
        }

        let builder_end = self
            .group_builder
            .as_ref()
            .expect("group builder was initialized")
            .end;
        if self.column_index < builder_end {
            let (display_column, column) = &self.demand.column_keys()[self.column_index];
            let builder = self
                .group_builder
                .as_mut()
                .expect("group builder remains initialized");
            (*display_column, column).hash(&mut builder.hasher);
            builder.columns.push((*display_column, column.clone()));
            self.column_index += 1;
            self.projection_visits.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }

        let builder = self
            .group_builder
            .take()
            .expect("completed projection group has a builder");
        let mut hasher = builder.hasher;
        builder.columns.len().hash(&mut hasher);
        let columns = ProjectedColumns::from_owned(builder.columns, hasher.finish());
        self.projected_groups
            .insert(builder.column_tile, columns.clone());
        self.pending_group = Some((builder.column_tile, columns));
        self.emit_row_tile = u64::try_from(self.rectangles[self.rectangle_index].row_start)
            .map_err(|_| TableDataError::invalid("tile row exceeds u64"))?;
        self.stage = CursorStage::EmitRows;
        Ok(())
    }

    fn emit_one_row(&mut self) -> Result<Option<PlannedRequest<ColumnKey>>, TableDataError> {
        let rectangle = self.rectangles[self.rectangle_index];
        let row_end = u64::try_from(rectangle.row_end)
            .map_err(|_| TableDataError::invalid("tile row end exceeds u64"))?;
        if self.emit_row_tile >= row_end {
            self.pending_group = None;
            self.stage = CursorStage::DiscoverGroup;
            return Ok(None);
        }
        let (column_tile, columns) = self
            .pending_group
            .as_ref()
            .ok_or_else(|| TableDataError::invalid("row emission has no projected group"))?;
        let coordinate = TileCoordinate::new(self.emit_row_tile, *column_tile);
        let rows = tile_row_range(coordinate, self.shape, self.row_count)?.ok_or_else(|| {
            TableDataError::invalid("clamped planning row unexpectedly lies outside the source")
        })?;
        let request = PlannedRequest {
            demand_epoch: self.demand.epoch(),
            priority: self.priority,
            rows,
            lease_ordinal: 0,
            key: TileCacheKey {
                data_generation: self.demand.data_generation(),
                coordinate,
                columns: columns.clone(),
            },
        };
        self.emit_row_tile += 1;
        Ok(Some(request))
    }

    fn prepare_rectangle_slice(&mut self) {
        let rectangle = self.rectangles[self.rectangle_index];
        let shape_columns = u64::from(self.shape.columns);
        self.column_index = self.demand.column_keys().partition_point(|(index, _)| {
            u128::from(index.get() / shape_columns) < rectangle.column_start
        });
        self.column_end = self.demand.column_keys().partition_point(|(index, _)| {
            u128::from(index.get() / shape_columns) < rectangle.column_end
        });
        self.slice_ready = true;
        self.preflight_group = None;
    }

    fn advance_rectangle(&mut self) {
        self.rectangle_index += 1;
        self.slice_ready = false;
        self.column_index = 0;
        self.column_end = 0;
        self.preflight_group = None;
        self.group_builder = None;
    }

    fn column_tile_at(&self, index: usize) -> u64 {
        self.demand.column_keys()[index].0.get() / u64::from(self.shape.columns)
    }

    fn group_end_index(&self, column_tile: u64) -> usize {
        self.demand.column_keys().partition_point(|(index, _)| {
            index.get() / u64::from(self.shape.columns) <= column_tile
        })
    }
}

fn clamp_row_rectangles(
    rectangles: Vec<TileRectangle>,
    row_count: TableIndex,
    shape: TileShape,
) -> Result<Vec<TileRectangle>, TableDataError> {
    let shape_rows = u128::from(shape.rows);
    let maximum_row_tiles = u128::from(row_count.get())
        .checked_add(shape_rows - 1)
        .ok_or_else(|| TableDataError::invalid("source row-tile count overflowed u128"))?
        / shape_rows;
    Ok(rectangles
        .into_iter()
        .filter_map(|mut rectangle| {
            rectangle.row_start = rectangle.row_start.min(maximum_row_tiles);
            rectangle.row_end = rectangle.row_end.min(maximum_row_tiles);
            (rectangle.row_start < rectangle.row_end).then_some(rectangle)
        })
        .collect())
}

#[derive(Clone, Copy)]
struct TileRectangle {
    row_start: u128,
    row_end: u128,
    column_start: u128,
    column_end: u128,
}

impl TileRectangle {
    fn intersection(self, other: Self) -> Option<Self> {
        let intersection = Self {
            row_start: self.row_start.max(other.row_start),
            row_end: self.row_end.min(other.row_end),
            column_start: self.column_start.max(other.column_start),
            column_end: self.column_end.min(other.column_end),
        };
        (intersection.row_start < intersection.row_end
            && intersection.column_start < intersection.column_end)
            .then_some(intersection)
    }
}

fn tier_tile_rectangles<ColumnKey: TableKey>(
    demand: &TableViewportDemand<ColumnKey>,
    priority: DemandPriority,
    shape: TileShape,
) -> Result<Vec<TileRectangle>, TableDataError> {
    let target = match priority {
        DemandPriority::Visible => demand.visible().regions(),
        DemandPriority::Overscan => demand.overscan().regions(),
        DemandPriority::Predicted => demand.predicted().regions(),
    };
    let higher = match priority {
        DemandPriority::Visible => &[][..],
        DemandPriority::Overscan => demand.visible().regions(),
        DemandPriority::Predicted => demand.overscan().regions(),
    };
    let mut pieces = disjoint_tile_rectangles(target, shape)?;
    for cut in disjoint_tile_rectangles(higher, shape)? {
        pieces = pieces
            .into_iter()
            .flat_map(|piece| subtract_rectangle(piece, cut))
            .collect();
    }
    Ok(pieces)
}

fn disjoint_tile_rectangles(
    regions: &[CellRange],
    shape: TileShape,
) -> Result<Vec<TileRectangle>, TableDataError> {
    let mut disjoint = Vec::new();
    for region in regions {
        let (row_start, row_end, _) = tile_span(region.rows, shape.rows)?;
        let (column_start, column_end, _) = tile_span(region.columns, shape.columns)?;
        let rectangle = TileRectangle {
            row_start: u128::from(row_start),
            row_end: u128::from(row_end),
            column_start: u128::from(column_start),
            column_end: u128::from(column_end),
        };
        let mut additions = vec![rectangle];
        for existing in &disjoint {
            additions = additions
                .into_iter()
                .flat_map(|addition| subtract_rectangle(addition, *existing))
                .collect();
        }
        disjoint.extend(additions);
    }
    Ok(disjoint)
}

fn subtract_rectangle(rectangle: TileRectangle, cut: TileRectangle) -> Vec<TileRectangle> {
    let Some(intersection) = rectangle.intersection(cut) else {
        return vec![rectangle];
    };
    let mut pieces = Vec::with_capacity(4);
    if rectangle.row_start < intersection.row_start {
        pieces.push(TileRectangle {
            row_start: rectangle.row_start,
            row_end: intersection.row_start,
            column_start: rectangle.column_start,
            column_end: rectangle.column_end,
        });
    }
    if intersection.row_end < rectangle.row_end {
        pieces.push(TileRectangle {
            row_start: intersection.row_end,
            row_end: rectangle.row_end,
            column_start: rectangle.column_start,
            column_end: rectangle.column_end,
        });
    }
    if rectangle.column_start < intersection.column_start {
        pieces.push(TileRectangle {
            row_start: intersection.row_start,
            row_end: intersection.row_end,
            column_start: rectangle.column_start,
            column_end: intersection.column_start,
        });
    }
    if intersection.column_end < rectangle.column_end {
        pieces.push(TileRectangle {
            row_start: intersection.row_start,
            row_end: intersection.row_end,
            column_start: intersection.column_end,
            column_end: rectangle.column_end,
        });
    }
    pieces
}

fn tile_span(range: AxisRange, shape: u32) -> Result<(u64, u64, u128), TableDataError> {
    let shape = u128::from(shape);
    let start = u128::from(range.start().get()) / shape;
    let end = u128::from(range.end_exclusive().get())
        .checked_add(shape - 1)
        .ok_or_else(|| TableDataError::invalid("tile span overflowed u128"))?
        / shape;
    let count = end
        .checked_sub(start)
        .ok_or_else(|| TableDataError::invalid("tile span is reversed"))?;
    Ok((
        u64::try_from(start).map_err(|_| TableDataError::invalid("tile start exceeds u64"))?,
        u64::try_from(end).map_err(|_| TableDataError::invalid("tile end exceeds u64"))?,
        count,
    ))
}

fn tile_row_range(
    coordinate: TileCoordinate,
    shape: TileShape,
    row_count: TableIndex,
) -> Result<Option<AxisRange>, TableDataError> {
    let start = u128::from(coordinate.row_tile)
        .checked_mul(u128::from(shape.rows))
        .ok_or_else(|| TableDataError::invalid("tile row start overflowed u128"))?;
    if start >= u128::from(row_count.get()) {
        return Ok(None);
    }
    let end = start
        .checked_add(u128::from(shape.rows))
        .ok_or_else(|| TableDataError::invalid("tile row end overflowed u128"))?
        .min(u128::from(row_count.get()));
    Ok(Some(
        AxisRange::from_u64(
            u64::try_from(start)
                .map_err(|_| TableDataError::invalid("tile row start exceeds u64"))?,
            u64::try_from(end).map_err(|_| TableDataError::invalid("tile row end exceeds u64"))?,
        )
        .map_err(|error| TableDataError::invalid(error.to_string()))?,
    ))
}

pub(super) const fn priority_rank(priority: DemandPriority) -> u8 {
    match priority {
        DemandPriority::Visible => 0,
        DemandPriority::Overscan => 1,
        DemandPriority::Predicted => 2,
    }
}

pub(super) struct ValidatedTile<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    pub(super) request: TileRequest<ColumnKey>,
    pub(super) payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
}

type ValidatedBatchResult<CellInput, RowKey, ColumnKey> =
    Result<Vec<ValidatedTile<CellInput, RowKey, ColumnKey>>, TableDataError>;

#[derive(Clone, Copy, Eq, PartialEq)]
enum LoadedBatchValidationPhase {
    Preflight,
    InitOriginalSlots,
    InitCurrentSlots,
    MapCurrentSlots,
    MatchLoaded,
    CompareKeyProjection,
    CheckMissingCurrent,
    SelectCurrent,
    CheckReturnedColumns,
    PrepareCanonical,
    InitCanonical,
    CheckRows,
    FinishTile,
    Complete,
}

pub(super) enum LoadedBatchValidationProgress<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    Pending { projection_visit: bool },
    Complete(Result<Vec<ValidatedTile<CellInput, RowKey, ColumnKey>>, TableDataError>),
}

/// Exact whole-batch validation whose every variable-size stage advances one
/// primitive per call. No worker-owned cache, snapshot, retry, or request
/// metadata is mutated until the completed result is installed by the worker.
pub(super) struct LoadedBatchValidationCursor<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    original: Arc<Vec<TileRequest<ColumnKey>>>,
    current: Vec<TileRequest<ColumnKey>>,
    current_original_positions: Vec<usize>,
    loaded: std::vec::IntoIter<LoadedTile<CellInput, RowKey, ColumnKey>>,
    loaded_count: usize,
    canonical_rows: PersistentHashMap<(u64, u64), Arc<[Option<RowKey>]>>,
    phase: LoadedBatchValidationPhase,
    cursor: usize,
    original_seen: Vec<bool>,
    current_slot_by_original: Vec<Option<usize>>,
    retained: Vec<Option<LoadedTile<CellInput, RowKey, ColumnKey>>>,
    candidate: Option<LoadedTile<CellInput, RowKey, ColumnKey>>,
    candidate_original: usize,
    candidate_current: Option<usize>,
    projection: usize,
    current_tile: Option<LoadedTile<CellInput, RowKey, ColumnKey>>,
    row_count: usize,
    row_identity: (u64, u64),
    canonical_seed: Option<Arc<[Option<RowKey>]>>,
    staged_rows: FxHashMap<(u64, u64), Vec<Option<RowKey>>>,
    validated: Vec<ValidatedTile<CellInput, RowKey, ColumnKey>>,
    outcome: Option<ValidatedBatchResult<CellInput, RowKey, ColumnKey>>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    LoadedBatchValidationCursor<CellInput, RowKey, ColumnKey>
{
    pub(super) fn current_requests(&self) -> &[TileRequest<ColumnKey>] {
        &self.current
    }

    pub(super) fn new(
        original: Arc<Vec<TileRequest<ColumnKey>>>,
        current: Vec<TileRequest<ColumnKey>>,
        current_original_positions: Vec<usize>,
        loaded: Vec<LoadedTile<CellInput, RowKey, ColumnKey>>,
        canonical_rows: PersistentHashMap<(u64, u64), Arc<[Option<RowKey>]>>,
    ) -> Self {
        let loaded_count = loaded.len();
        Self {
            original,
            current,
            current_original_positions,
            loaded: loaded.into_iter(),
            loaded_count,
            canonical_rows,
            phase: LoadedBatchValidationPhase::Preflight,
            cursor: 0,
            original_seen: Vec::new(),
            current_slot_by_original: Vec::new(),
            retained: Vec::new(),
            candidate: None,
            candidate_original: 0,
            candidate_current: None,
            projection: 0,
            current_tile: None,
            row_count: 0,
            row_identity: (0, 0),
            canonical_seed: None,
            staged_rows: FxHashMap::default(),
            validated: Vec::new(),
            outcome: None,
        }
    }

    /// The phase machine validates one bounded batch member or one payload
    /// field per call and cannot publish a partially validated batch.
    #[allow(clippy::too_many_lines)]
    pub(super) fn advance(
        &mut self,
    ) -> LoadedBatchValidationProgress<CellInput, RowKey, ColumnKey> {
        use LoadedBatchValidationPhase as Phase;
        match self.phase {
            Phase::Preflight => {
                if self.loaded_count > self.original.len() {
                    return self.fail("loader returned more tiles than the original request batch");
                }
                if self.current.len() != self.current_original_positions.len() {
                    return self.fail("current completion membership is internally inconsistent");
                }
                self.cursor = 0;
                self.phase = Phase::InitOriginalSlots;
            }
            Phase::InitOriginalSlots => {
                if self.cursor < self.original.len() {
                    let Some(expected) = self
                        .original
                        .first()
                        .and_then(|first| first.attempt_generation.checked_add(self.cursor as u64))
                    else {
                        return self.fail("loader request batch attempt range overflowed");
                    };
                    if self.original[self.cursor].attempt_generation != expected {
                        return self.fail(
                            "loader request batch contains a duplicate or noncontiguous attempt id",
                        );
                    }
                    self.original_seen.push(false);
                    self.current_slot_by_original.push(None);
                    self.cursor += 1;
                } else {
                    self.cursor = 0;
                    self.phase = Phase::InitCurrentSlots;
                }
            }
            Phase::InitCurrentSlots => {
                if self.cursor < self.current.len() {
                    self.retained.push(None);
                    self.cursor += 1;
                } else {
                    self.cursor = 0;
                    self.phase = Phase::MapCurrentSlots;
                }
            }
            Phase::MapCurrentSlots => {
                if let Some(&original_position) = self.current_original_positions.get(self.cursor) {
                    if original_position >= self.original.len()
                        || self.current_slot_by_original[original_position].is_some()
                        || self.current[self.cursor].attempt_generation
                            != self.original[original_position].attempt_generation
                    {
                        return self
                            .fail("current completion membership is internally inconsistent");
                    }
                    self.current_slot_by_original[original_position] = Some(self.cursor);
                    self.cursor += 1;
                } else {
                    self.phase = Phase::MatchLoaded;
                }
            }
            Phase::MatchLoaded => {
                let Some(tile) = self.loaded.next() else {
                    self.cursor = 0;
                    self.phase = Phase::CheckMissingCurrent;
                    return LoadedBatchValidationProgress::Pending {
                        projection_visit: false,
                    };
                };
                let Some(first_attempt) = self
                    .original
                    .first()
                    .map(|request| request.attempt_generation)
                else {
                    return self.fail("loader returned a tile for an empty request batch");
                };
                let Some(offset) = tile.attempt_generation.checked_sub(first_attempt) else {
                    return self.fail("loader returned an unrequested tile attempt id");
                };
                let Ok(original_position) = usize::try_from(offset) else {
                    return self.fail("loader returned an unrequested tile attempt id");
                };
                let Some(request) = self.original.get(original_position) else {
                    return self.fail("loader returned an unrequested tile attempt id");
                };
                if request.attempt_generation != tile.attempt_generation {
                    return self.fail("loader returned an unrequested tile attempt id");
                }
                if self.original_seen[original_position] {
                    return self.fail("loader returned a duplicate tile in one batch");
                }
                if tile.key.data_generation != request.key.data_generation
                    || tile.key.coordinate != request.key.coordinate
                    || tile.key.columns.len() != request.key.columns.len()
                {
                    return self.fail(
                        "loader returned a tile key that does not match its original attempt",
                    );
                }
                self.candidate_original = original_position;
                self.candidate_current = self.current_slot_by_original[original_position];
                self.candidate = Some(tile);
                self.projection = 0;
                self.phase = Phase::CompareKeyProjection;
            }
            Phase::CompareKeyProjection => {
                let request = &self.original[self.candidate_original];
                let tile = self
                    .candidate
                    .as_ref()
                    .expect("projection comparison has a loaded candidate");
                if let Some(expected) = request.key.columns.get(self.projection) {
                    if tile.key.columns.get(self.projection) != Some(expected) {
                        return self.fail(
                            "loader returned a tile key that does not match its original attempt",
                        );
                    }
                    self.projection += 1;
                    return LoadedBatchValidationProgress::Pending {
                        projection_visit: true,
                    };
                }
                self.original_seen[self.candidate_original] = true;
                let tile = self
                    .candidate
                    .take()
                    .expect("completed key comparison retains its loaded tile");
                if let Some(current) = self.candidate_current {
                    self.retained[current] = Some(tile);
                }
                self.phase = Phase::MatchLoaded;
            }
            Phase::CheckMissingCurrent => {
                if self.cursor < self.retained.len() {
                    if self.retained[self.cursor].is_none() {
                        return self.fail("loader omitted a requested tile from its batch");
                    }
                    self.cursor += 1;
                } else {
                    self.cursor = 0;
                    self.phase = Phase::SelectCurrent;
                }
            }
            Phase::SelectCurrent => {
                let Some(slot) = self.retained.get_mut(self.cursor) else {
                    self.phase = Phase::Complete;
                    self.outcome = Some(Ok(std::mem::take(&mut self.validated)));
                    return self.complete();
                };
                let tile = slot.take().expect("current completion member was checked");
                let request = &self.current[self.cursor];
                if tile.attempt_generation != request.attempt_generation {
                    return self.fail("loader returned a mismatched tile attempt id");
                }
                if tile.rows != request.rows {
                    return self.fail("loader returned a noncanonical tile row range");
                }
                let Ok(row_count) = usize::try_from(request.rows.len()) else {
                    return self.fail("tile row count cannot fit host memory indexing");
                };
                if tile.row_keys.len() != row_count {
                    return self
                        .fail("loader row-key count does not match the requested row range");
                }
                if tile.columns.len() != request.key.columns.len() {
                    return self
                        .fail("loader returned stable columns in a different projection or order");
                }
                let Some(expected_cells) = row_count.checked_mul(tile.columns.len()) else {
                    return self.fail("tile row-major cell count overflowed usize");
                };
                if tile.cells.len() != expected_cells {
                    return self.fail(
                        "loader cell count does not match rows times columns in row-major order",
                    );
                }
                if tile.declared_payload_bytes == 0 {
                    return self.fail("loader must declare a nonzero retained payload byte size");
                }
                self.row_count = row_count;
                self.current_tile = Some(tile);
                self.projection = 0;
                self.phase = Phase::CheckReturnedColumns;
            }
            Phase::CheckReturnedColumns => {
                let request = &self.current[self.cursor];
                let tile = self
                    .current_tile
                    .as_ref()
                    .expect("returned-column validation has a current tile");
                if let Some(column) = tile.columns.get(self.projection) {
                    if request.key.columns.get(self.projection).map(|(_, key)| key) != Some(column)
                    {
                        return self.fail(
                            "loader returned stable columns in a different projection or order",
                        );
                    }
                    self.projection += 1;
                    return LoadedBatchValidationProgress::Pending {
                        projection_visit: true,
                    };
                }
                self.phase = Phase::PrepareCanonical;
            }
            Phase::PrepareCanonical => {
                let request = &self.current[self.cursor];
                self.row_identity = (request.key.data_generation, request.key.coordinate.row_tile);
                if let Some(staged) = self.staged_rows.get(&self.row_identity) {
                    if staged.len() != self.row_count {
                        return self.fail(
                            "canonical row-key block length does not match the tile row range",
                        );
                    }
                    self.cursor_row_reset();
                    self.phase = Phase::CheckRows;
                } else {
                    self.canonical_seed = self.canonical_rows.get(&self.row_identity).cloned();
                    if self
                        .canonical_seed
                        .as_ref()
                        .is_some_and(|seed| seed.len() != self.row_count)
                    {
                        return self.fail(
                            "canonical row-key block length does not match the tile row range",
                        );
                    }
                    self.staged_rows
                        .insert(self.row_identity, Vec::with_capacity(self.row_count));
                    self.projection = 0;
                    self.phase = Phase::InitCanonical;
                }
            }
            Phase::InitCanonical => {
                if self.projection < self.row_count {
                    let value = self
                        .canonical_seed
                        .as_ref()
                        .and_then(|seed| seed.get(self.projection))
                        .cloned()
                        .unwrap_or(None);
                    self.staged_rows
                        .get_mut(&self.row_identity)
                        .expect("canonical staging bucket was initialized")
                        .push(value);
                    self.projection += 1;
                } else {
                    self.canonical_seed = None;
                    self.cursor_row_reset();
                    self.phase = Phase::CheckRows;
                }
            }
            Phase::CheckRows => {
                if self.projection < self.row_count {
                    let tile = self
                        .current_tile
                        .as_ref()
                        .expect("row validation has a current tile");
                    let incoming = match &tile.row_keys[self.projection] {
                        TableLoadState::Ready(key) | TableLoadState::Stale(key) => Some(key),
                        TableLoadState::Loading
                        | TableLoadState::Empty
                        | TableLoadState::Error(_) => None,
                    };
                    let canonical = &mut self
                        .staged_rows
                        .get_mut(&self.row_identity)
                        .expect("canonical staging bucket remains live")[self.projection];
                    if let (Some(existing), Some(incoming)) = (canonical.as_ref(), incoming)
                        && existing != incoming
                    {
                        return self.fail("loader returned conflicting row keys for one row tile");
                    }
                    if canonical.is_none() {
                        *canonical = incoming.cloned();
                    }
                    self.projection += 1;
                } else {
                    self.phase = Phase::FinishTile;
                }
            }
            Phase::FinishTile => {
                let loaded = self
                    .current_tile
                    .take()
                    .expect("validated tile is finalized once");
                let request = self.current[self.cursor].clone();
                self.validated.push(ValidatedTile {
                    request,
                    payload: Arc::new(TilePayload {
                        key: loaded.key,
                        attempt_generation: loaded.attempt_generation,
                        rows: loaded.rows,
                        row_keys: loaded.row_keys,
                        columns: loaded.columns,
                        cells: loaded.cells,
                        declared_payload_bytes: loaded.declared_payload_bytes,
                    }),
                });
                self.cursor += 1;
                self.phase = Phase::SelectCurrent;
            }
            Phase::Complete => return self.complete(),
        }
        LoadedBatchValidationProgress::Pending {
            projection_visit: false,
        }
    }

    fn cursor_row_reset(&mut self) {
        self.projection = 0;
    }

    fn fail(
        &mut self,
        message: &'static str,
    ) -> LoadedBatchValidationProgress<CellInput, RowKey, ColumnKey> {
        self.phase = LoadedBatchValidationPhase::Complete;
        self.outcome = Some(Err(TableDataError::invalid(message)));
        self.complete()
    }

    fn complete(&mut self) -> LoadedBatchValidationProgress<CellInput, RowKey, ColumnKey> {
        LoadedBatchValidationProgress::Complete(
            self.outcome
                .take()
                .expect("loaded batch validation completes exactly once"),
        )
    }
}
