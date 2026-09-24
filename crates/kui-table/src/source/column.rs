use std::fmt;
use std::sync::Arc;

use arc_swap::ArcSwapOption;
use kui::component::AnyView;
use kui::component::primitives::TextView;
use kui::composites::{
    AxisExtentProvider, AxisExtentSnapshot, AxisExtents, AxisGeometryError, AxisRange, TableIndex,
};

use super::change::ChangeBroadcaster;
use super::{
    ColumnRevisions, ReorderRequest, ResizeRequest, SortDescriptor, TableChangeListener,
    TableChangeSet, TableDataError, TableErrorKind, TableKey, TableLoadState, TableSourceBinding,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColumnWidthKind {
    Fixed(f64),
    Flex { weight: f64, min: f64 },
    Intrinsic { min: f64, max: f64 },
}

/// Validated column sizing policy. Invalid geometry cannot be represented.
///
/// Policies retain the caller's finite `f64` values for configuration and
/// persistence. Layout canonicalizes effective widths and flex weights into
/// the positive renderable `f32` interval before aggregate arithmetic, so
/// descriptors, provider metrics, and rendered placeholders agree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnWidth(ColumnWidthKind);

impl ColumnWidth {
    pub fn fixed(width: impl Into<f64>) -> Result<Self, TableDataError> {
        let width = width.into();
        if !width.is_finite() || width <= 0.0 {
            return Err(TableDataError::invalid(
                "fixed column width must be finite and positive",
            ));
        }
        Ok(Self(ColumnWidthKind::Fixed(width)))
    }

    pub fn flex(weight: impl Into<f64>, min: impl Into<f64>) -> Result<Self, TableDataError> {
        let weight = weight.into();
        let min = min.into();
        if !weight.is_finite() || weight <= 0.0 || !min.is_finite() || min < 0.0 {
            return Err(TableDataError::invalid(
                "flex weight must be positive and finite and minimum must be finite and nonnegative",
            ));
        }
        Ok(Self(ColumnWidthKind::Flex { weight, min }))
    }

    pub fn intrinsic(min: impl Into<f64>, max: impl Into<f64>) -> Result<Self, TableDataError> {
        let min = min.into();
        let max = max.into();
        if !min.is_finite() || min < 0.0 || !max.is_finite() || max <= 0.0 || max < min {
            return Err(TableDataError::invalid(
                "intrinsic bounds must be finite, nonnegative, positive at max, and ordered",
            ));
        }
        Ok(Self(ColumnWidthKind::Intrinsic { min, max }))
    }

    pub(crate) const fn kind(self) -> ColumnWidthKind {
        self.0
    }
}

pub(crate) fn canonical_column_extent(value: f64) -> f64 {
    f64::from(value.clamp(f64::from(f32::MIN_POSITIVE), f64::from(f32::MAX)) as f32)
}

pub(crate) fn publish_layout_cache(
    cache: &ArcSwapOption<ColumnLayoutSnapshot>,
    candidate: Arc<ColumnLayoutSnapshot>,
) -> Arc<ColumnLayoutSnapshot> {
    let mut current = cache.load_full();
    loop {
        if let Some(current) = &current
            && current.constraint_width.to_bits() == candidate.constraint_width.to_bits()
            && current.revisions == candidate.revisions
        {
            return Arc::clone(current);
        }
        let previous = cache.compare_and_swap(&current, Some(Arc::clone(&candidate)));
        let swapped = match (&*previous, &current) {
            (None, None) => true,
            (Some(previous), Some(current)) => Arc::ptr_eq(previous, current),
            _ => false,
        };
        if swapped {
            return candidate;
        }
        current = (*previous).clone();
    }
}

pub struct TableHeaderBuildContext<'a, ColumnKey> {
    pub key: &'a ColumnKey,
    pub display_column: TableIndex,
    pub committed_sort: &'a [SortDescriptor<ColumnKey>],
}

pub struct TableCellBuildContext<'a, CellInput, ColumnKey> {
    pub input: &'a CellInput,
    pub column_key: &'a ColumnKey,
    pub display_row: TableIndex,
    pub display_column: TableIndex,
    pub is_stale: bool,
}

pub type TableHeaderBuilder<ColumnKey> =
    Arc<dyn for<'a> Fn(TableHeaderBuildContext<'a, ColumnKey>) -> Box<dyn AnyView> + Send + Sync>;

pub type TableCellBuilder<CellInput, ColumnKey> = Arc<
    dyn for<'a> Fn(TableCellBuildContext<'a, CellInput, ColumnKey>) -> Box<dyn AnyView>
        + Send
        + Sync,
>;

pub type TableCellAccessibleValueProjection<CellInput> =
    Arc<dyn Fn(&CellInput) -> Arc<str> + Send + Sync>;

/// Source-owned policy for a user resize.
///
/// A minimum is always explicit; the maximum is optional. This keeps product
/// policy out of Table while still making invalid or contradictory geometry
/// unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnResizeBounds {
    minimum: f64,
    maximum: Option<f64>,
}

impl ColumnResizeBounds {
    pub fn new(minimum: impl Into<f64>, maximum: Option<f64>) -> Result<Self, TableDataError> {
        let minimum = minimum.into();
        if !minimum.is_finite() || minimum <= 0.0 {
            return Err(TableDataError::invalid(
                "column resize minimum must be finite and positive",
            ));
        }
        if maximum.is_some_and(|maximum| !maximum.is_finite() || maximum < minimum) {
            return Err(TableDataError::invalid(
                "column resize maximum must be finite and no smaller than the minimum",
            ));
        }
        Ok(Self { minimum, maximum })
    }

    #[must_use]
    pub const fn minimum(self) -> f64 {
        self.minimum
    }

    #[must_use]
    pub const fn maximum(self) -> Option<f64> {
        self.maximum
    }

    pub fn clamp(self, width: f64) -> Result<f64, TableDataError> {
        if !width.is_finite() {
            return Err(TableDataError::invalid(
                "column resize width must be finite",
            ));
        }
        Ok(width
            .max(self.minimum)
            .min(self.maximum.unwrap_or(f64::MAX)))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColumnCapabilities {
    pub sortable: bool,
    pub resize_bounds: Option<ColumnResizeBounds>,
    pub reorderable: bool,
    pub row_header: bool,
}

pub struct TableColumnDescriptor<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    key: ColumnKey,
    accessible_label: Arc<str>,
    cell_accessible_value: TableCellAccessibleValueProjection<CellInput>,
    width: ColumnWidth,
    capabilities: ColumnCapabilities,
    header: TableHeaderBuilder<ColumnKey>,
    cell: TableCellBuilder<CellInput, ColumnKey>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for TableColumnDescriptor<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            key: self.key.clone(),
            accessible_label: Arc::clone(&self.accessible_label),
            cell_accessible_value: Arc::clone(&self.cell_accessible_value),
            width: self.width,
            capabilities: self.capabilities,
            header: Arc::clone(&self.header),
            cell: Arc::clone(&self.cell),
        }
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> fmt::Debug
    for TableColumnDescriptor<CellInput, ColumnKey>
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TableColumnDescriptor")
            .field("key", &self.key)
            .field("accessible_label", &self.accessible_label)
            .field("width", &self.width)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    TableColumnDescriptor<CellInput, ColumnKey>
{
    pub fn custom(
        key: ColumnKey,
        accessible_label: impl Into<Arc<str>>,
        width: ColumnWidth,
        capabilities: ColumnCapabilities,
        header: TableHeaderBuilder<ColumnKey>,
        cell: TableCellBuilder<CellInput, ColumnKey>,
        cell_accessible_value: TableCellAccessibleValueProjection<CellInput>,
    ) -> Self {
        Self {
            key,
            accessible_label: accessible_label.into(),
            cell_accessible_value,
            width,
            capabilities,
            header,
            cell,
        }
    }

    pub fn text(
        key: ColumnKey,
        accessible_label: impl Into<Arc<str>>,
        width: ColumnWidth,
        capabilities: ColumnCapabilities,
    ) -> Self
    where
        CellInput: ToString,
    {
        let accessible_label = accessible_label.into();
        let header_label = Arc::clone(&accessible_label);
        Self::custom(
            key,
            accessible_label,
            width,
            capabilities,
            Arc::new(move |_| {
                Box::new(TextView::new(header_label.to_string())) as Box<dyn AnyView>
            }),
            Arc::new(|context| {
                Box::new(TextView::new(context.input.to_string())) as Box<dyn AnyView>
            }),
            Arc::new(|input| Arc::from(input.to_string())),
        )
    }

    pub fn key(&self) -> &ColumnKey {
        &self.key
    }

    pub fn accessible_label(&self) -> &str {
        &self.accessible_label
    }

    pub(crate) fn shared_accessible_label(&self) -> Arc<str> {
        Arc::clone(&self.accessible_label)
    }

    pub fn width(&self) -> ColumnWidth {
        self.width
    }

    pub fn capabilities(&self) -> ColumnCapabilities {
        self.capabilities
    }

    pub fn with_width(&self, width: ColumnWidth) -> Self {
        let mut descriptor = self.clone();
        descriptor.width = width;
        descriptor
    }

    pub fn with_capabilities(&self, capabilities: ColumnCapabilities) -> Self {
        let mut descriptor = self.clone();
        descriptor.capabilities = capabilities;
        descriptor
    }

    pub fn cell_accessible_value(&self, input: &CellInput) -> Arc<str> {
        (self.cell_accessible_value)(input)
    }

    pub fn build_header(
        &self,
        context: TableHeaderBuildContext<'_, ColumnKey>,
    ) -> Box<dyn AnyView> {
        (self.header)(context)
    }

    pub fn build_cell(
        &self,
        context: TableCellBuildContext<'_, CellInput, ColumnKey>,
    ) -> Box<dyn AnyView> {
        (self.cell)(context)
    }

    pub(crate) fn same_content_as(&self, other: &Self) -> bool {
        self.key == other.key
            && self.accessible_label == other.accessible_label
            && self.width == other.width
            && self.capabilities == other.capabilities
            && Arc::ptr_eq(&self.header, &other.header)
            && Arc::ptr_eq(&self.cell, &other.cell)
            && Arc::ptr_eq(&self.cell_accessible_value, &other.cell_accessible_value)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnMeasurement<ColumnKey> {
    pub key: ColumnKey,
    pub index: TableIndex,
    pub extent: f64,
}

/// Immutable column lineage captured for an intrinsic measurement batch.
///
/// Metric revisions are intentionally excluded: a concurrent resize or width
/// override does not invalidate otherwise-current intrinsic content.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColumnMeasurementOrigin {
    content: u64,
    order: u64,
    schema: u64,
}

impl ColumnMeasurementOrigin {
    #[must_use]
    pub const fn new(content: u64, order: u64, schema: u64) -> Self {
        Self {
            content,
            order,
            schema,
        }
    }

    #[must_use]
    pub const fn from_revisions(revisions: ColumnRevisions) -> Self {
        Self::new(revisions.content, revisions.order, revisions.schema)
    }

    #[must_use]
    pub const fn matches(self, revisions: ColumnRevisions) -> bool {
        self.content == revisions.content
            && self.order == revisions.order
            && self.schema == revisions.schema
    }
}

/// One atomically stamped intrinsic measurement submission.
///
/// The origin applies to every entry and must be retained unchanged across
/// backpressure retries. Sources validate it both before enqueue and again at
/// worker commit time to close the enqueue-to-apply race.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnMeasurementBatch<ColumnKey> {
    origin: ColumnMeasurementOrigin,
    measurements: Arc<[ColumnMeasurement<ColumnKey>]>,
}

impl<ColumnKey> ColumnMeasurementBatch<ColumnKey> {
    pub fn new(
        origin: ColumnMeasurementOrigin,
        measurements: impl Into<Arc<[ColumnMeasurement<ColumnKey>]>>,
    ) -> Self {
        Self {
            origin,
            measurements: measurements.into(),
        }
    }

    #[must_use]
    pub const fn origin(&self) -> ColumnMeasurementOrigin {
        self.origin
    }

    #[must_use]
    pub fn measurements(&self) -> &[ColumnMeasurement<ColumnKey>] {
        &self.measurements
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnLayoutBlockSummary {
    pub range: AxisRange,
    pub fixed_and_min_total: f64,
    pub flex_weight_total: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnLayoutSummary {
    pub fixed_and_min_total: f64,
    pub flex_weight_total: f64,
    pub block_summaries: Arc<[ColumnLayoutBlockSummary]>,
}

#[derive(Clone, Debug)]
pub struct ColumnLayoutSnapshot {
    pub revisions: ColumnRevisions,
    pub constraint_width: f64,
    pub metrics: AxisExtentSnapshot,
    pub total_estimate: f64,
}

impl ColumnLayoutSnapshot {
    /// Return a persistent one-column preview over this committed layout.
    pub fn sparse_resize_preview(
        &self,
        column: TableIndex,
        width: f64,
    ) -> Result<Self, TableDataError> {
        sparse_resize_preview(self.clone(), column, width)
    }
}

#[derive(Clone, Debug)]
struct ResizePreviewMetrics {
    base: AxisExtentSnapshot,
    column: TableIndex,
    extent: f64,
}

impl AxisExtentProvider for ResizePreviewMetrics {
    fn count(&self) -> TableIndex {
        self.base.count()
    }

    fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
        let mut extent = self.base.extent_for_range(range)?;
        if range.contains(self.column) {
            extent += self.extent - self.base.extent_at(self.column)?;
        }
        if !extent.is_finite() {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        if !range.is_empty() && extent <= 0.0 {
            return Err(AxisGeometryError::ZeroExtent);
        }
        Ok(extent)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn metric_nodes_visited(&self, range: AxisRange) -> usize {
        self.base
            .metric_nodes_visited_for_range(range)
            .saturating_add(1)
    }
}

fn sparse_resize_preview(
    committed: ColumnLayoutSnapshot,
    column: TableIndex,
    width: f64,
) -> Result<ColumnLayoutSnapshot, TableDataError> {
    if !width.is_finite() || width <= 0.0 {
        return Err(TableDataError::invalid(
            "resize preview width must be finite and positive",
        ));
    }
    if column >= committed.metrics.count() {
        return Err(TableDataError::new(
            TableErrorKind::StaleIntent,
            "resize preview column left the captured snapshot",
        ));
    }
    let width = canonical_column_extent(width);
    let previous = committed.metrics.extent_at(column).map_err(|error| {
        TableDataError::invalid(format!("invalid resize preview geometry: {error}"))
    })?;
    let metrics = AxisExtents::provider_backed(Arc::new(ResizePreviewMetrics {
        base: committed.metrics,
        column,
        extent: width,
    }))
    .map_err(|error| TableDataError::invalid(format!("invalid resize preview geometry: {error}")))?
    .snapshot();
    let total_estimate = committed.total_estimate + width - previous;
    if !total_estimate.is_finite() || total_estimate < 0.0 {
        return Err(TableDataError::invalid(
            "resize preview total extent is not representable",
        ));
    }
    Ok(ColumnLayoutSnapshot {
        revisions: committed.revisions,
        constraint_width: committed.constraint_width,
        metrics,
        total_estimate,
    })
}

pub trait TableColumnSnapshot<CellInput: Send + Sync + 'static, ColumnKey: TableKey>:
    Send + Sync
{
    fn revisions(&self) -> ColumnRevisions;
    fn column_count(&self) -> TableIndex;
    fn column_key(&self, column: TableIndex) -> TableLoadState<ColumnKey>;
    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<CellInput, ColumnKey>>>;
    fn metrics(&self) -> AxisExtentSnapshot;
    fn layout_summary(&self) -> ColumnLayoutSummary;
    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError>;
    fn layout_for_resize_preview(
        &self,
        constraint_width: f64,
        column: &ColumnKey,
        observed_index: TableIndex,
        width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError>;
    /// Returns the current display index when this source provides inverse
    /// stable-key lookup. Synthetic/lazy projections may return `None` without
    /// scanning their logical universe.
    fn display_index_of(&self, key: &ColumnKey) -> Option<TableIndex>;
}

pub type TableColumnBinding<CellInput, ColumnKey> =
    TableSourceBinding<dyn TableColumnSnapshot<CellInput, ColumnKey>>;

pub trait TableColumnSource<CellInput: Send + Sync + 'static, ColumnKey: TableKey>:
    Send + Sync
{
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>;
    /// Capture the current immutable snapshot and install a live listener as
    /// one atomic source binding. A racing publication cannot be absent from
    /// both results, though it may appear in both.
    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableColumnBinding<CellInput, ColumnKey>, TableDataError>;
    fn request_resize(&self, request: ResizeRequest<ColumnKey>) -> super::IntentReceipt;
    fn request_reorder(&self, request: ReorderRequest<ColumnKey>) -> super::IntentReceipt;
    /// Enqueue a lineage-stamped intrinsic measurement batch without blocking.
    ///
    /// Mutable implementations must reject a non-current origin before
    /// enqueue and validate it again while holding the eventual commit lock.
    fn try_submit_measurements(
        &self,
        batch: ColumnMeasurementBatch<ColumnKey>,
    ) -> Result<(), TableDataError>;
}

pub struct SyntheticTableColumnSource<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    snapshot: Arc<SyntheticTableColumnSnapshot<CellInput, ColumnKey>>,
    changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for SyntheticTableColumnSource<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            snapshot: Arc::clone(&self.snapshot),
            changes: self.changes.clone(),
        }
    }
}

pub struct SyntheticTableColumnSnapshot<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    count: TableIndex,
    metrics: AxisExtentSnapshot,
    width: ColumnWidth,
    descriptor:
        Arc<dyn Fn(TableIndex) -> TableColumnDescriptor<CellInput, ColumnKey> + Send + Sync>,
    layout_summary: ColumnLayoutSummary,
    layout_cache: ArcSwapOption<ColumnLayoutSnapshot>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    SyntheticTableColumnSource<CellInput, ColumnKey>
{
    /// Creates a constant-storage synthetic source with one uniform width
    /// policy. The descriptor projection must be deterministic and produce an
    /// injective stable key for every in-range logical index.
    pub fn new(
        count: TableIndex,
        width: ColumnWidth,
        descriptor: impl Fn(TableIndex) -> TableColumnDescriptor<CellInput, ColumnKey>
        + Send
        + Sync
        + 'static,
    ) -> Result<Self, TableDataError> {
        if matches!(width.kind(), ColumnWidthKind::Intrinsic { .. }) {
            return Err(TableDataError::invalid(
                "synthetic columns cannot use intrinsic widths because the constant-storage source cannot publish intrinsic measurements",
            ));
        }
        let logical_count = count.get() as f64;
        let (represented_floor, flex_weight) = match width.kind() {
            ColumnWidthKind::Fixed(width) => (canonical_column_extent(width), 0.0),
            ColumnWidthKind::Flex { weight, min } => (
                canonical_column_extent(min),
                canonical_column_extent(weight),
            ),
            ColumnWidthKind::Intrinsic { min, .. } => (canonical_column_extent(min), 0.0),
        };
        let fixed_and_min_total = represented_floor * logical_count;
        let flex_weight_total = flex_weight * logical_count;
        if !fixed_and_min_total.is_finite() || !flex_weight_total.is_finite() {
            return Err(TableDataError::invalid(
                "synthetic column aggregates exceed representable geometry",
            ));
        }
        let metrics = AxisExtents::uniform(count, represented_floor)
            .map_err(|error| {
                TableDataError::invalid(format!("invalid synthetic column metrics: {error}"))
            })?
            .snapshot();
        let block_summaries = if count == TableIndex::ZERO {
            Arc::from([])
        } else {
            Arc::from([ColumnLayoutBlockSummary {
                range: AxisRange::new(TableIndex::ZERO, count).map_err(|error| {
                    TableDataError::invalid(format!("invalid synthetic column range: {error}"))
                })?,
                fixed_and_min_total,
                flex_weight_total,
            }])
        };
        Ok(Self {
            snapshot: Arc::new(SyntheticTableColumnSnapshot {
                count,
                metrics,
                width,
                descriptor: Arc::new(descriptor),
                layout_summary: ColumnLayoutSummary {
                    fixed_and_min_total,
                    flex_weight_total,
                    block_summaries,
                },
                layout_cache: ArcSwapOption::empty(),
            }),
            changes: ChangeBroadcaster::default(),
        })
    }

    pub fn snapshot(&self) -> Arc<SyntheticTableColumnSnapshot<CellInput, ColumnKey>> {
        Arc::clone(&self.snapshot)
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    SyntheticTableColumnSnapshot<CellInput, ColumnKey>
{
    #[cfg(feature = "test-introspection")]
    pub const fn storage_units(&self) -> usize {
        1
    }

    fn resolve_layout(
        &self,
        constraint_width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        if !constraint_width.is_finite() || constraint_width < 0.0 {
            return Err(TableDataError::invalid(
                "column layout constraint must be finite and nonnegative",
            ));
        }
        let logical_count = self.count.get() as f64;
        let resolved = match self.width.kind() {
            ColumnWidthKind::Fixed(width) => canonical_column_extent(width),
            ColumnWidthKind::Intrinsic { min, .. } => canonical_column_extent(min),
            ColumnWidthKind::Flex { min, .. } => {
                let share = if self.count == TableIndex::ZERO {
                    0.0
                } else {
                    constraint_width / logical_count
                };
                canonical_column_extent(share.max(min))
            }
        };
        let metrics = if matches!(
            self.width.kind(),
            ColumnWidthKind::Fixed(_) | ColumnWidthKind::Intrinsic { .. }
        ) {
            self.metrics.clone()
        } else {
            AxisExtents::uniform(self.count, resolved)
                .map_err(|error| {
                    TableDataError::invalid(format!("invalid synthetic column metrics: {error}"))
                })?
                .snapshot()
        };
        let total_estimate = metrics.estimated_total().map_err(|error| {
            TableDataError::invalid(format!("invalid synthetic column metrics: {error}"))
        })?;
        Ok(ColumnLayoutSnapshot {
            revisions: ColumnRevisions::default(),
            constraint_width,
            metrics,
            total_estimate,
        })
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    TableColumnSnapshot<CellInput, ColumnKey>
    for SyntheticTableColumnSnapshot<CellInput, ColumnKey>
{
    fn revisions(&self) -> ColumnRevisions {
        ColumnRevisions::default()
    }

    fn column_count(&self) -> TableIndex {
        self.count
    }

    fn column_key(&self, column: TableIndex) -> TableLoadState<ColumnKey> {
        if column < self.count {
            TableLoadState::Ready((self.descriptor)(column).key().clone())
        } else {
            TableLoadState::Empty
        }
    }

    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<CellInput, ColumnKey>>> {
        if column < self.count {
            let descriptor = (self.descriptor)(column);
            let mut capabilities = descriptor.capabilities();
            capabilities.resize_bounds = None;
            capabilities.reorderable = false;
            TableLoadState::Ready(Arc::new(
                descriptor
                    .with_width(self.width)
                    .with_capabilities(capabilities),
            ))
        } else {
            TableLoadState::Empty
        }
    }

    fn metrics(&self) -> AxisExtentSnapshot {
        self.metrics.clone()
    }

    fn layout_summary(&self) -> ColumnLayoutSummary {
        self.layout_summary.clone()
    }

    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError> {
        if let Some(cached) = self.layout_cache.load_full()
            && cached.constraint_width.to_bits() == constraint_width.to_bits()
        {
            return Ok((*cached).clone());
        }
        let layout = Arc::new(self.resolve_layout(constraint_width)?);
        Ok((*publish_layout_cache(&self.layout_cache, layout)).clone())
    }

    fn layout_for_resize_preview(
        &self,
        constraint_width: f64,
        column: &ColumnKey,
        observed_index: TableIndex,
        width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        match self.column_key(observed_index) {
            TableLoadState::Ready(observed) if &observed == column => {}
            TableLoadState::Error(error) => return Err(error),
            _ => {
                return Err(TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "resize preview stable key no longer matches its observed index",
                ));
            }
        }
        let descriptor = match self.descriptor(observed_index) {
            TableLoadState::Ready(descriptor) if descriptor.key() == column => descriptor,
            TableLoadState::Error(error) => return Err(error),
            _ => {
                return Err(TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "resize preview descriptor is unavailable or no longer matches its stable key",
                ));
            }
        };
        let bounds = descriptor.capabilities().resize_bounds.ok_or_else(|| {
            TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize preview column is no longer resizable",
            )
        })?;
        let committed = self.resolve_layout(constraint_width)?;
        committed.sparse_resize_preview(observed_index, bounds.clamp(width)?)
    }

    fn display_index_of(&self, _key: &ColumnKey) -> Option<TableIndex> {
        // Inverting an arbitrary synthetic key projection would require a
        // logical-count scan. This immutable synthetic source therefore leaves
        // inverse lookup unsupported; consumers retain ready key/index pairs.
        None
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> TableColumnSource<CellInput, ColumnKey>
    for SyntheticTableColumnSource<CellInput, ColumnKey>
{
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>> {
        self.snapshot.clone()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableColumnBinding<CellInput, ColumnKey>, TableDataError> {
        self.changes.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>> =
                self.snapshot.clone();
            snapshot
        })
    }

    fn request_resize(&self, request: ResizeRequest<ColumnKey>) -> super::IntentReceipt {
        super::IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("synthetic source is immutable"),
        }
    }

    fn request_reorder(&self, request: ReorderRequest<ColumnKey>) -> super::IntentReceipt {
        super::IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("synthetic source is immutable"),
        }
    }

    fn try_submit_measurements(
        &self,
        _batch: ColumnMeasurementBatch<ColumnKey>,
    ) -> Result<(), TableDataError> {
        Err(TableDataError::invalid("synthetic source is immutable"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_reuses_the_shared_accessible_label_allocation() {
        let label: Arc<str> = Arc::from("Quantity");
        let descriptor = TableColumnDescriptor::<u64, u64>::text(
            7,
            Arc::clone(&label),
            ColumnWidth::fixed(80.0).unwrap(),
            ColumnCapabilities::default(),
        );

        assert!(Arc::ptr_eq(&label, &descriptor.shared_accessible_label()));
    }

    #[test]
    fn resize_bounds_require_an_explicit_positive_minimum_and_ordered_optional_maximum() {
        assert!(ColumnResizeBounds::new(0.0, None).is_err());
        assert!(ColumnResizeBounds::new(f64::NAN, None).is_err());
        assert!(ColumnResizeBounds::new(24.0, Some(23.0)).is_err());
        assert!(ColumnResizeBounds::new(24.0, Some(f64::INFINITY)).is_err());
    }

    #[test]
    fn resize_bounds_clamp_to_the_configured_minimum_without_an_arbitrary_maximum() {
        let bounds = ColumnResizeBounds::new(24.0, None).unwrap();
        assert_eq!(bounds.clamp(1.0).unwrap(), 24.0);
        assert_eq!(bounds.clamp(1.0e200).unwrap(), 1.0e200);
    }

    #[test]
    fn deep_resize_preview_is_one_sparse_metric_override() {
        let count = TableIndex::new(1_000_000_000);
        let deep = TableIndex::new(999_999_999);
        let metrics = AxisExtents::uniform(count, 100.0).unwrap().snapshot();
        let committed = ColumnLayoutSnapshot {
            revisions: ColumnRevisions::default(),
            constraint_width: 800.0,
            total_estimate: metrics.estimated_total().unwrap(),
            metrics: metrics.clone(),
        };

        let preview = sparse_resize_preview(committed.clone(), deep, 225.0).unwrap();

        assert_eq!(preview.metrics.extent_at(deep).unwrap(), 225.0);
        assert_eq!(
            preview
                .metrics
                .extent_at(TableIndex::new(999_999_998))
                .unwrap(),
            100.0,
        );
        assert_eq!(preview.total_estimate, committed.total_estimate + 125.0);
        assert!(
            preview
                .metrics
                .metric_nodes_visited_for_range(AxisRange::new(deep, count).unwrap())
                < 32,
        );
        assert!(committed.metrics.same_state(&metrics));
    }

    #[test]
    fn valid_tiny_width_canonicalization_stays_positive() {
        assert_eq!(
            canonical_column_extent(f64::MIN_POSITIVE) as f32,
            f32::MIN_POSITIVE
        );
    }
}
