use std::fmt;
#[cfg(feature = "test-introspection")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use arc_swap::{ArcSwap, ArcSwapOption};
use kui::RuntimeContext;
use kui::composites::{
    AxisExtentProvider, AxisExtentSnapshot, AxisExtents, AxisGeometryError, AxisPosition,
    AxisRange, TableIndex,
};
use parking_lot::Mutex;
#[cfg(feature = "test-introspection")]
use tokio::sync::Notify;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::change::ChangeBroadcaster;
use super::column::{ColumnWidthKind, canonical_column_extent, publish_layout_cache};
use super::column_index::{ExactScalar, directed_threshold};
use super::{
    ColumnChangeKind, ColumnChangeSet, ColumnLayoutBlockSummary, ColumnLayoutSnapshot,
    ColumnLayoutSummary, ColumnMeasurementBatch, ColumnMetricDamage, ColumnRevisions, ColumnWidth,
    IntentReceipt, ReorderRequest, ResizeRequest, TableChangeListener, TableChangeSet,
    TableColumnBinding, TableColumnDescriptor, TableColumnSnapshot, TableColumnSource,
    TableDataError, TableErrorKind, TableKey, TableLoadState,
};

type KeyProjection<ColumnKey> = Arc<dyn Fn(TableIndex) -> ColumnKey + Send + Sync>;
type DescriptorProjection<CellInput, ColumnKey> = Arc<
    dyn Fn(TableIndex, &ColumnKey) -> TableColumnDescriptor<CellInput, ColumnKey> + Send + Sync,
>;

/// One slot in a repeating production column pattern.
///
/// Both projections must be deterministic. The key projection must be
/// injective across all in-range logical indices, and the descriptor
/// projection must return that projected key. These requirements let the
/// source preserve stable identity without retaining per-column metadata.
pub struct PatternedTableColumnClass<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    width: ColumnWidth,
    key: KeyProjection<ColumnKey>,
    descriptor: DescriptorProjection<CellInput, ColumnKey>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for PatternedTableColumnClass<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            width: self.width,
            key: Arc::clone(&self.key),
            descriptor: Arc::clone(&self.descriptor),
        }
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> fmt::Debug
    for PatternedTableColumnClass<CellInput, ColumnKey>
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PatternedTableColumnClass")
            .field("width", &self.width)
            .finish_non_exhaustive()
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    PatternedTableColumnClass<CellInput, ColumnKey>
{
    pub fn new(
        width: ColumnWidth,
        key: impl Fn(TableIndex) -> ColumnKey + Send + Sync + 'static,
        descriptor: impl Fn(TableIndex, &ColumnKey) -> TableColumnDescriptor<CellInput, ColumnKey>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            width,
            key: Arc::new(key),
            descriptor: Arc::new(descriptor),
        }
    }

    #[must_use]
    pub const fn width(&self) -> ColumnWidth {
        self.width
    }
}

#[derive(Clone, Debug)]
struct PeriodicColumnMetrics {
    count: TableIndex,
    extents: Arc<[f64]>,
    cycle_total: ExactScalar,
}

impl PeriodicColumnMetrics {
    fn new(count: TableIndex, extents: Arc<[f64]>) -> Result<Self, TableDataError> {
        if extents.is_empty() {
            return Err(TableDataError::invalid(
                "patterned column metrics require a nonempty pattern",
            ));
        }
        let mut cycle_total = ExactScalar::default();
        for extent in extents.iter().copied() {
            if !extent.is_finite() || extent <= 0.0 {
                return Err(TableDataError::invalid(
                    "patterned column metrics must be finite and positive",
                ));
            }
            cycle_total = cycle_total
                .checked_add(ExactScalar::from_canonical(extent).map_err(TableDataError::invalid)?)
                .map_err(TableDataError::invalid)?;
        }
        Ok(Self {
            count,
            extents,
            cycle_total,
        })
    }

    fn range_extent_with_work(&self, range: AxisRange) -> Result<(f64, usize), AxisGeometryError> {
        if range.end_exclusive() > self.count {
            return Err(AxisGeometryError::InvalidRange);
        }
        if range.is_empty() {
            return Ok((0.0, 0));
        }

        let pattern_len =
            u64::try_from(self.extents.len()).map_err(|_| AxisGeometryError::IndexOverflow)?;
        let start_slot = range.start().get() % pattern_len;
        let mut remaining = range.len();
        let head = remaining.min(pattern_len - start_slot);
        let start_slot =
            usize::try_from(start_slot).map_err(|_| AxisGeometryError::IndexOverflow)?;
        let head_len = usize::try_from(head).map_err(|_| AxisGeometryError::IndexOverflow)?;
        let mut total = exact_extent_sum(&self.extents[start_slot..start_slot + head_len])?;
        let mut work = head_len;
        remaining -= head;

        let full_cycles = remaining / pattern_len;
        if full_cycles != 0 {
            total = total
                .checked_add(
                    self.cycle_total
                        .checked_mul_u64(full_cycles)
                        .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
                )
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
            work = work.saturating_add(1);
        }

        let tail = remaining % pattern_len;
        if tail != 0 {
            let tail = usize::try_from(tail).map_err(|_| AxisGeometryError::IndexOverflow)?;
            total = total
                .checked_add(exact_extent_sum(&self.extents[..tail])?)
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
            work = work.saturating_add(tail);
        }
        let total = total
            .to_f64()
            .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
        if total <= 0.0 {
            return Err(AxisGeometryError::ZeroExtent);
        }
        Ok((total, work))
    }

    fn advance(
        &self,
        position: AxisPosition,
        delta: f64,
    ) -> Result<AxisPosition, AxisGeometryError> {
        if !delta.is_finite() {
            return Err(AxisGeometryError::NonFiniteOffset);
        }
        if self.count == TableIndex::ZERO {
            return Ok(AxisPosition::START);
        }
        if position.leading() > self.count
            || (position.leading() == self.count && position.intra_cell() != 0.0)
        {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        let boundary_tolerance =
            f64::EPSILON * (delta.abs() + self.extents[0].abs()).max(1.0) * 8.0;
        if delta >= 0.0 {
            self.advance_forward(position, delta, boundary_tolerance)
        } else {
            self.advance_backward(position, -delta, boundary_tolerance)
        }
    }

    fn advance_forward(
        &self,
        position: AxisPosition,
        mut remaining: f64,
        boundary_tolerance: f64,
    ) -> Result<AxisPosition, AxisGeometryError> {
        let pattern_len =
            u64::try_from(self.extents.len()).map_err(|_| AxisGeometryError::IndexOverflow)?;
        let cycle = self
            .cycle_total
            .to_f64()
            .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
        let mut index = position.leading().get();
        if index == self.count.get() {
            return AxisPosition::new(self.count, 0.0);
        }
        let current = self.extents[(index % pattern_len) as usize];
        let available = current - position.intra_cell();
        if remaining < available && available - remaining > boundary_tolerance {
            return AxisPosition::new(position.leading(), position.intra_cell() + remaining);
        }
        remaining = (remaining - available).max(0.0);
        index += 1;

        while index < self.count.get() && !index.is_multiple_of(pattern_len) {
            let extent = self.extents[(index % pattern_len) as usize];
            if remaining < extent && extent - remaining > boundary_tolerance {
                return AxisPosition::new(TableIndex::new(index), remaining);
            }
            remaining = (remaining - extent).max(0.0);
            index += 1;
        }

        let available_cycles = (self.count.get() - index) / pattern_len;
        let cycles = ((remaining / cycle).floor() as u64).min(available_cycles);
        index += cycles * pattern_len;
        remaining -= cycles as f64 * cycle;
        if remaining.abs() <= boundary_tolerance {
            remaining = 0.0;
        }

        while index < self.count.get() {
            let extent = self.extents[(index % pattern_len) as usize];
            if remaining < extent && extent - remaining > boundary_tolerance {
                return AxisPosition::new(TableIndex::new(index), remaining.max(0.0));
            }
            remaining = (remaining - extent).max(0.0);
            index += 1;
        }
        AxisPosition::new(self.count, 0.0)
    }

    fn advance_backward(
        &self,
        position: AxisPosition,
        mut remaining: f64,
        boundary_tolerance: f64,
    ) -> Result<AxisPosition, AxisGeometryError> {
        let pattern_len =
            u64::try_from(self.extents.len()).map_err(|_| AxisGeometryError::IndexOverflow)?;
        let cycle = self
            .cycle_total
            .to_f64()
            .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
        let mut index = position.leading().get();
        if remaining < position.intra_cell()
            && position.intra_cell() - remaining > boundary_tolerance
        {
            return AxisPosition::new(position.leading(), position.intra_cell() - remaining);
        }
        remaining = (remaining - position.intra_cell()).max(0.0);
        if remaining <= boundary_tolerance {
            return AxisPosition::new(TableIndex::new(index), 0.0);
        }

        while index > 0 && !index.is_multiple_of(pattern_len) {
            let previous = index - 1;
            let extent = self.extents[(previous % pattern_len) as usize];
            if remaining < extent && extent - remaining > boundary_tolerance {
                return AxisPosition::new(TableIndex::new(previous), extent - remaining);
            }
            remaining = (remaining - extent).max(0.0);
            index = previous;
            if remaining <= boundary_tolerance {
                return AxisPosition::new(TableIndex::new(index), 0.0);
            }
        }

        let available_cycles = index / pattern_len;
        let cycles = ((remaining / cycle).floor() as u64).min(available_cycles);
        index -= cycles * pattern_len;
        remaining -= cycles as f64 * cycle;
        if remaining.abs() <= boundary_tolerance {
            return AxisPosition::new(TableIndex::new(index), 0.0);
        }

        while index > 0 {
            let previous = index - 1;
            let extent = self.extents[(previous % pattern_len) as usize];
            if remaining < extent && extent - remaining > boundary_tolerance {
                return AxisPosition::new(TableIndex::new(previous), (extent - remaining).max(0.0));
            }
            remaining = (remaining - extent).max(0.0);
            index = previous;
            if remaining <= boundary_tolerance {
                return AxisPosition::new(TableIndex::new(index), 0.0);
            }
        }
        Ok(AxisPosition::START)
    }
}

fn exact_extent_sum(extents: &[f64]) -> Result<ExactScalar, AxisGeometryError> {
    let mut total = ExactScalar::default();
    for extent in extents.iter().copied() {
        total = total
            .checked_add(
                ExactScalar::from_canonical(extent)
                    .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
            )
            .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
    }
    Ok(total)
}

impl AxisExtentProvider for PeriodicColumnMetrics {
    fn count(&self) -> TableIndex {
        self.count
    }

    fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
        self.range_extent_with_work(range).map(|(extent, _)| extent)
    }

    fn advance_position(
        &self,
        position: AxisPosition,
        delta: f64,
    ) -> Option<Result<AxisPosition, AxisGeometryError>> {
        Some(self.advance(position, delta))
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn metric_nodes_visited(&self, range: AxisRange) -> usize {
        self.range_extent_with_work(range)
            .map_or(0, |(_, work)| work)
    }
}

#[derive(Clone, Copy, Debug)]
struct FlexEvent {
    threshold: f64,
    weight: ExactScalar,
    activates: bool,
}

struct PatternedLayoutInputs {
    extents: Vec<f64>,
    fixed_total: ExactScalar,
    flex_floor_total: ExactScalar,
    flex_capacity_total: ExactScalar,
    events: Vec<FlexEvent>,
    maximum: f64,
}

pub struct PatternedTableColumnSnapshot<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    count: TableIndex,
    classes: Arc<[PatternedTableColumnClass<CellInput, ColumnKey>]>,
    intrinsic: Arc<[Option<f64>]>,
    revisions: ColumnRevisions,
    metrics: AxisExtentSnapshot,
    summary: ColumnLayoutSummary,
    layout_cache: ArcSwapOption<ColumnLayoutSnapshot>,
    #[cfg(feature = "test-introspection")]
    descriptor_projections: Arc<AtomicU64>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> fmt::Debug
    for PatternedTableColumnSnapshot<CellInput, ColumnKey>
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PatternedTableColumnSnapshot")
            .field("count", &self.count)
            .field("pattern_class_count", &self.classes.len())
            .field("revisions", &self.revisions)
            .finish_non_exhaustive()
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    PatternedTableColumnSnapshot<CellInput, ColumnKey>
{
    #[must_use]
    pub fn pattern_class_count(&self) -> usize {
        self.classes.len()
    }

    #[must_use]
    pub fn intrinsic_class_count(&self) -> usize {
        self.classes
            .iter()
            .filter(|class| matches!(class.width.kind(), ColumnWidthKind::Intrinsic { .. }))
            .count()
    }

    /// Number of retained pattern entries, excluding the one replaceable
    /// derived-layout cache. This accounts for one class, one intrinsic slot,
    /// and one committed base-metric extent per pattern position.
    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn retained_pattern_storage_units(&self) -> usize {
        self.classes
            .len()
            .saturating_add(self.intrinsic.len())
            .saturating_add(self.classes.len())
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn descriptor_projection_count(&self) -> u64 {
        self.descriptor_projections.load(Ordering::Relaxed)
    }

    fn class_at(
        &self,
        column: TableIndex,
    ) -> Option<&PatternedTableColumnClass<CellInput, ColumnKey>> {
        if column >= self.count {
            return None;
        }
        let pattern_len = u64::try_from(self.classes.len()).ok()?;
        let slot = usize::try_from(column.get() % pattern_len).ok()?;
        self.classes.get(slot)
    }

    fn layout_inputs(&self) -> Result<PatternedLayoutInputs, TableDataError> {
        let mut extents = Vec::with_capacity(self.classes.len());
        let mut fixed_total = ExactScalar::default();
        let mut flex_floor_total = ExactScalar::default();
        let mut flex_capacity_total = ExactScalar::default();
        let mut events = Vec::new();
        let maximum = canonical_column_extent(f64::from(f32::MAX));

        for (slot, class) in self.classes.iter().enumerate() {
            let occurrences = pattern_occurrences(self.count, self.classes.len(), slot)?;
            match class.width.kind() {
                ColumnWidthKind::Fixed(width) => {
                    let width = canonical_column_extent(width);
                    extents.push(width);
                    fixed_total = add_canonical_product(fixed_total, width, occurrences)?;
                }
                ColumnWidthKind::Intrinsic { min, .. } => {
                    let width =
                        self.intrinsic[slot].unwrap_or_else(|| canonical_column_extent(min));
                    extents.push(width);
                    fixed_total = add_canonical_product(fixed_total, width, occurrences)?;
                }
                ColumnWidthKind::Flex { weight, min } => {
                    let weight = canonical_column_extent(weight);
                    let min = canonical_column_extent(min);
                    extents.push(min);
                    if occurrences == 0 {
                        continue;
                    }
                    let weighted_occurrences = ExactScalar::from_canonical(weight)
                        .and_then(|weight| weight.checked_mul_u64(occurrences))
                        .map_err(TableDataError::invalid)?;
                    flex_floor_total = add_canonical_product(flex_floor_total, min, occurrences)?;
                    flex_capacity_total =
                        add_canonical_product(flex_capacity_total, maximum, occurrences)?;
                    events.push(FlexEvent {
                        threshold: directed_threshold(min, weight)?,
                        weight: weighted_occurrences,
                        activates: true,
                    });
                    events.push(FlexEvent {
                        threshold: directed_threshold(maximum, weight)?,
                        weight: weighted_occurrences,
                        activates: false,
                    });
                }
            }
        }

        Ok(PatternedLayoutInputs {
            extents,
            fixed_total,
            flex_floor_total,
            flex_capacity_total,
            events,
            maximum,
        })
    }

    fn resolved_pattern(&self, constraint_width: f64) -> Result<Arc<[f64]>, TableDataError> {
        if !constraint_width.is_finite() || constraint_width < 0.0 {
            return Err(TableDataError::invalid(
                "column layout constraint must be finite and nonnegative",
            ));
        }
        let PatternedLayoutInputs {
            mut extents,
            fixed_total,
            flex_floor_total,
            flex_capacity_total,
            events,
            maximum,
        } = self.layout_inputs()?;
        if events.is_empty() {
            return Ok(extents.into());
        }
        let fixed_total_rounded = fixed_total.to_f64().map_err(TableDataError::invalid)?;
        let flex_floor_rounded = flex_floor_total.to_f64().map_err(TableDataError::invalid)?;
        let flex_capacity_rounded = flex_capacity_total
            .to_f64()
            .map_err(TableDataError::invalid)?;
        let requested = (constraint_width - fixed_total_rounded)
            .max(0.0)
            .max(flex_floor_rounded)
            .min(flex_capacity_rounded);
        if requested <= flex_floor_rounded {
            return Ok(extents.into());
        }
        if requested >= flex_capacity_rounded {
            for (slot, class) in self.classes.iter().enumerate() {
                if matches!(class.width.kind(), ColumnWidthKind::Flex { .. }) {
                    extents[slot] = maximum;
                }
            }
            return Ok(extents.into());
        }

        let lambda = resolve_flex_scale(events, flex_floor_total, requested)?;
        for (slot, class) in self.classes.iter().enumerate() {
            if let ColumnWidthKind::Flex { weight, min } = class.width.kind() {
                let weight = canonical_column_extent(weight);
                let min = canonical_column_extent(min);
                let width = canonical_column_extent((lambda * weight).clamp(min, maximum));
                if !width.is_finite() || width <= 0.0 {
                    return Err(TableDataError::invalid(
                        "resolved flex column width is not representable",
                    ));
                }
                extents[slot] = width;
            }
        }
        Ok(extents.into())
    }

    fn resolve_layout(
        &self,
        constraint_width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        let provider =
            PeriodicColumnMetrics::new(self.count, self.resolved_pattern(constraint_width)?)?;
        let metrics = AxisExtents::provider_backed(Arc::new(provider))
            .map_err(|error| {
                TableDataError::invalid(format!("invalid patterned column metrics: {error}"))
            })?
            .snapshot();
        let total_estimate = metrics.estimated_total().map_err(|error| {
            TableDataError::invalid(format!("invalid patterned column metrics: {error}"))
        })?;
        Ok(ColumnLayoutSnapshot {
            revisions: self.revisions,
            constraint_width,
            metrics,
            total_estimate,
        })
    }
}

fn resolve_flex_scale(
    mut events: Vec<FlexEvent>,
    flex_floor_total: ExactScalar,
    requested: f64,
) -> Result<f64, TableDataError> {
    events.sort_unstable_by(|left, right| left.threshold.total_cmp(&right.threshold));
    let mut current = Compensated::from_exact(flex_floor_total)?;
    let mut previous_threshold = 0.0;
    let mut slope = ExactScalar::default();
    let mut cursor = 0;
    while cursor < events.len() {
        let threshold = events[cursor].threshold;
        let mut next = current;
        next.add_exact_product(threshold - previous_threshold, slope)?;
        if slope != ExactScalar::default() && requested <= next.value() {
            let local = divide_by_exact(current.difference_from(requested), slope)?;
            let lambda = previous_threshold + local;
            if !lambda.is_finite() || lambda < 0.0 {
                return Err(TableDataError::invalid(
                    "flex column sweep produced an invalid scale",
                ));
            }
            return Ok(lambda);
        }
        current = next;
        let mut activated = ExactScalar::default();
        let mut deactivated = ExactScalar::default();
        while cursor < events.len() && events[cursor].threshold.to_bits() == threshold.to_bits() {
            if events[cursor].activates {
                activated = activated
                    .checked_add(events[cursor].weight)
                    .map_err(TableDataError::invalid)?;
            } else {
                deactivated = deactivated
                    .checked_add(events[cursor].weight)
                    .map_err(TableDataError::invalid)?;
            }
            cursor += 1;
        }
        slope = slope
            .checked_add(activated)
            .and_then(|slope| slope.checked_sub(deactivated))
            .map_err(TableDataError::invalid)?;
        previous_threshold = threshold;
    }
    Err(TableDataError::invalid(
        "flex column sweep could not resolve the requested width",
    ))
}

#[derive(Clone, Copy, Debug)]
struct Compensated {
    sum: f64,
    correction: f64,
}

impl Compensated {
    const fn new(value: f64) -> Self {
        Self {
            sum: value,
            correction: 0.0,
        }
    }

    fn from_exact(value: ExactScalar) -> Result<Self, TableDataError> {
        let (sum, correction) = value.to_f64_pair().map_err(TableDataError::invalid)?;
        Ok(Self { sum, correction })
    }

    fn add(&mut self, value: f64) -> Result<(), TableDataError> {
        if !value.is_finite() {
            return Err(TableDataError::invalid(
                "flex layout contribution is not representable",
            ));
        }
        let next = self.sum + value;
        if !next.is_finite() {
            return Err(TableDataError::invalid(
                "flex layout area is not representable",
            ));
        }
        self.correction += if self.sum.abs() >= value.abs() {
            (self.sum - next) + value
        } else {
            (value - next) + self.sum
        };
        if !self.correction.is_finite() {
            return Err(TableDataError::invalid(
                "flex layout correction is not representable",
            ));
        }
        self.sum = next;
        Ok(())
    }

    fn add_exact_product(
        &mut self,
        multiplier: f64,
        exact: ExactScalar,
    ) -> Result<(), TableDataError> {
        if multiplier == 0.0 || exact == ExactScalar::default() {
            return Ok(());
        }
        let (high, low) = exact.to_f64_pair().map_err(TableDataError::invalid)?;
        self.add(multiplier * high)?;
        self.add(multiplier * low)
    }

    fn value(self) -> f64 {
        self.sum + self.correction
    }

    fn difference_from(self, target: f64) -> f64 {
        (target - self.sum) - self.correction
    }
}

fn divide_by_exact(numerator: f64, denominator: ExactScalar) -> Result<f64, TableDataError> {
    let (high, low) = denominator.to_f64_pair().map_err(TableDataError::invalid)?;
    if !numerator.is_finite() || numerator < 0.0 || !high.is_finite() || high <= 0.0 {
        return Err(TableDataError::invalid(
            "flex layout division is not representable",
        ));
    }
    let mut quotient = numerator / high;
    for _ in 0..2 {
        let mut product = Compensated::new(0.0);
        product.add(quotient * high)?;
        product.add(quotient * low)?;
        quotient += product.difference_from(numerator) / high;
    }
    if !quotient.is_finite() || quotient < 0.0 {
        return Err(TableDataError::invalid(
            "flex layout quotient is not representable",
        ));
    }
    Ok(quotient)
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    TableColumnSnapshot<CellInput, ColumnKey>
    for PatternedTableColumnSnapshot<CellInput, ColumnKey>
{
    fn revisions(&self) -> ColumnRevisions {
        self.revisions
    }

    fn column_count(&self) -> TableIndex {
        self.count
    }

    fn column_key(&self, column: TableIndex) -> TableLoadState<ColumnKey> {
        self.class_at(column)
            .map(|class| TableLoadState::Ready((class.key)(column)))
            .unwrap_or(TableLoadState::Empty)
    }

    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<CellInput, ColumnKey>>> {
        let Some(class) = self.class_at(column) else {
            return TableLoadState::Empty;
        };
        let key = (class.key)(column);
        #[cfg(feature = "test-introspection")]
        self.descriptor_projections.fetch_add(1, Ordering::Relaxed);
        let descriptor = (class.descriptor)(column, &key);
        if descriptor.key() != &key {
            return TableLoadState::Error(TableDataError::invalid(
                "patterned descriptor key does not match its stable key projection",
            ));
        }
        let mut capabilities = descriptor.capabilities();
        capabilities.resize_bounds = None;
        capabilities.reorderable = false;
        TableLoadState::Ready(Arc::new(
            descriptor
                .with_width(class.width)
                .with_capabilities(capabilities),
        ))
    }

    fn metrics(&self) -> AxisExtentSnapshot {
        self.metrics.clone()
    }

    fn layout_summary(&self) -> ColumnLayoutSummary {
        self.summary.clone()
    }

    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError> {
        if let Some(cached) = self.layout_cache.load_full()
            && cached.constraint_width.to_bits() == constraint_width.to_bits()
            && cached.revisions == self.revisions
        {
            return Ok((*cached).clone());
        }
        let layout = Arc::new(self.resolve_layout(constraint_width)?);
        Ok((*publish_layout_cache(&self.layout_cache, layout)).clone())
    }

    fn layout_for_resize_preview(
        &self,
        _constraint_width: f64,
        _column: &ColumnKey,
        _observed_index: TableIndex,
        _width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        Err(TableDataError::new(
            TableErrorKind::StaleIntent,
            "patterned columns are immutable and do not support resize previews",
        ))
    }

    fn display_index_of(&self, _key: &ColumnKey) -> Option<TableIndex> {
        None
    }
}

enum PatternedColumnWork<ColumnKey> {
    Measurements(ColumnMeasurementBatch<ColumnKey>),
}

struct PatternedColumnInner<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    snapshot: ArcSwap<PatternedTableColumnSnapshot<CellInput, ColumnKey>>,
    mutation: Mutex<()>,
    sequence: Mutex<u64>,
    changes: ChangeBroadcaster<TableChangeSet<ColumnKey>>,
    work_tx: mpsc::Sender<PatternedColumnWork<ColumnKey>>,
    cancellation: CancellationToken,
    #[cfg(feature = "test-introspection")]
    processed_measurement_batches: AtomicU64,
    #[cfg(feature = "test-introspection")]
    processed_measurement_batches_changed: Notify,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Drop
    for PatternedColumnInner<CellInput, ColumnKey>
{
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub struct PatternedTableColumnSource<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    inner: Arc<PatternedColumnInner<CellInput, ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for PatternedTableColumnSource<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    PatternedTableColumnSource<CellInput, ColumnKey>
{
    /// Creates an immutable-schema source whose finite pattern repeats over
    /// `count` logical columns. No descriptor or per-logical-index state is
    /// retained, and `count` has no framework-imposed maximum.
    pub fn new(
        runtime: RuntimeContext,
        count: TableIndex,
        classes: Vec<PatternedTableColumnClass<CellInput, ColumnKey>>,
    ) -> Result<Self, TableDataError> {
        if classes.is_empty() {
            return Err(TableDataError::invalid(
                "patterned column source requires a nonempty pattern",
            ));
        }
        let classes: Arc<[PatternedTableColumnClass<CellInput, ColumnKey>]> = classes.into();
        let intrinsic: Arc<[Option<f64>]> = vec![None; classes.len()].into();
        #[cfg(feature = "test-introspection")]
        let descriptor_projections = Arc::new(AtomicU64::new(0));
        let snapshot = build_snapshot(
            count,
            classes,
            intrinsic,
            ColumnRevisions::default(),
            #[cfg(feature = "test-introspection")]
            Arc::clone(&descriptor_projections),
        )?;
        let (work_tx, work_rx) = mpsc::channel(8);
        let cancellation = runtime.child_token();
        let inner = Arc::new(PatternedColumnInner {
            snapshot: ArcSwap::from(snapshot),
            mutation: Mutex::new(()),
            sequence: Mutex::new(0),
            changes: ChangeBroadcaster::default(),
            work_tx,
            cancellation: cancellation.clone(),
            #[cfg(feature = "test-introspection")]
            processed_measurement_batches: AtomicU64::new(0),
            #[cfg(feature = "test-introspection")]
            processed_measurement_batches_changed: Notify::new(),
        });
        runtime.spawn(patterned_column_worker(
            Arc::downgrade(&inner),
            work_rx,
            cancellation,
        ));
        Ok(Self { inner })
    }

    #[must_use]
    pub fn snapshot(&self) -> Arc<PatternedTableColumnSnapshot<CellInput, ColumnKey>> {
        self.inner.snapshot.load_full()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn descriptor_projection_count(&self) -> u64 {
        self.snapshot().descriptor_projection_count()
    }

    #[cfg(feature = "test-introspection")]
    #[must_use]
    pub fn processed_measurement_batches(&self) -> u64 {
        self.inner
            .processed_measurement_batches
            .load(Ordering::Acquire)
    }

    #[cfg(feature = "test-introspection")]
    pub async fn wait_for_processed_measurement_batches(&self, target: u64) {
        loop {
            let changed = self.inner.processed_measurement_batches_changed.notified();
            if self.processed_measurement_batches() >= target {
                return;
            }
            changed.await;
        }
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> TableColumnSource<CellInput, ColumnKey>
    for PatternedTableColumnSource<CellInput, ColumnKey>
{
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>> {
        self.inner.snapshot.load_full()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableColumnBinding<CellInput, ColumnKey>, TableDataError> {
        self.inner.changes.subscribe_and_snapshot(listener, || {
            let snapshot: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>> =
                self.inner.snapshot.load_full();
            snapshot
        })
    }

    fn request_resize(&self, request: ResizeRequest<ColumnKey>) -> IntentReceipt {
        IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("patterned column source is immutable"),
        }
    }

    fn request_reorder(&self, request: ReorderRequest<ColumnKey>) -> IntentReceipt {
        IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("patterned column source is immutable"),
        }
    }

    fn try_submit_measurements(
        &self,
        batch: ColumnMeasurementBatch<ColumnKey>,
    ) -> Result<(), TableDataError> {
        if !batch.origin().matches(self.snapshot().revisions) {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "column measurement origin is stale",
            ));
        }
        if batch
            .measurements()
            .iter()
            .any(|measurement| !measurement.extent.is_finite() || measurement.extent <= 0.0)
        {
            return Err(TableDataError::invalid(
                "column measurements must be finite and positive",
            ));
        }
        self.inner
            .work_tx
            .try_send(PatternedColumnWork::Measurements(batch))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    TableDataError::would_block("column measurement mailbox is saturated")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    TableDataError::invalid("column measurement worker is closed")
                }
            })
    }
}

fn pattern_occurrences(
    count: TableIndex,
    pattern_len: usize,
    slot: usize,
) -> Result<u64, TableDataError> {
    let pattern_len = u64::try_from(pattern_len)
        .map_err(|_| TableDataError::invalid("column pattern length exceeds u64"))?;
    let slot = u64::try_from(slot)
        .map_err(|_| TableDataError::invalid("column pattern slot exceeds u64"))?;
    let complete = count.get() / pattern_len;
    let remainder = count.get() % pattern_len;
    complete
        .checked_add(u64::from(slot < remainder))
        .ok_or_else(|| TableDataError::invalid("column pattern multiplicity exhausted"))
}

fn add_canonical_product(
    total: ExactScalar,
    value: f64,
    multiplicity: u64,
) -> Result<ExactScalar, TableDataError> {
    total
        .checked_add(
            ExactScalar::from_canonical(value)
                .and_then(|value| value.checked_mul_u64(multiplicity))
                .map_err(TableDataError::invalid)?,
        )
        .map_err(TableDataError::invalid)
}

fn build_snapshot<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    count: TableIndex,
    classes: Arc<[PatternedTableColumnClass<CellInput, ColumnKey>]>,
    intrinsic: Arc<[Option<f64>]>,
    revisions: ColumnRevisions,
    #[cfg(feature = "test-introspection")] descriptor_projections: Arc<AtomicU64>,
) -> Result<Arc<PatternedTableColumnSnapshot<CellInput, ColumnKey>>, TableDataError> {
    if classes.is_empty() || intrinsic.len() != classes.len() {
        return Err(TableDataError::invalid(
            "patterned column snapshot metadata is inconsistent",
        ));
    }
    let mut base_extents = Vec::with_capacity(classes.len());
    let mut fixed_and_min_total = ExactScalar::default();
    let mut flex_weight_total = ExactScalar::default();
    for (slot, class) in classes.iter().enumerate() {
        let occurrences = pattern_occurrences(count, classes.len(), slot)?;
        let (extent, flex_weight) = match class.width.kind() {
            ColumnWidthKind::Fixed(width) => (canonical_column_extent(width), 0.0),
            ColumnWidthKind::Flex { weight, min } => (
                canonical_column_extent(min),
                canonical_column_extent(weight),
            ),
            ColumnWidthKind::Intrinsic { min, .. } => (
                intrinsic[slot].unwrap_or_else(|| canonical_column_extent(min)),
                0.0,
            ),
        };
        base_extents.push(extent);
        fixed_and_min_total = add_canonical_product(fixed_and_min_total, extent, occurrences)?;
        if flex_weight != 0.0 {
            flex_weight_total = add_canonical_product(flex_weight_total, flex_weight, occurrences)?;
        }
    }
    let fixed_and_min_total = fixed_and_min_total
        .to_f64()
        .map_err(TableDataError::invalid)?;
    let flex_weight_total = flex_weight_total
        .to_f64()
        .map_err(TableDataError::invalid)?;
    let metrics = AxisExtents::provider_backed(Arc::new(PeriodicColumnMetrics::new(
        count,
        base_extents.into(),
    )?))
    .map_err(|error| TableDataError::invalid(format!("invalid patterned column metrics: {error}")))?
    .snapshot();
    let block_summaries = if count == TableIndex::ZERO {
        Arc::from([])
    } else {
        Arc::from([ColumnLayoutBlockSummary {
            range: AxisRange::new(TableIndex::ZERO, count).map_err(|error| {
                TableDataError::invalid(format!("invalid patterned column range: {error}"))
            })?,
            fixed_and_min_total,
            flex_weight_total,
        }])
    };
    Ok(Arc::new(PatternedTableColumnSnapshot {
        count,
        classes,
        intrinsic,
        revisions,
        metrics,
        summary: ColumnLayoutSummary {
            fixed_and_min_total,
            flex_weight_total,
            block_summaries,
        },
        layout_cache: ArcSwapOption::empty(),
        #[cfg(feature = "test-introspection")]
        descriptor_projections,
    }))
}

async fn patterned_column_worker<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    inner: Weak<PatternedColumnInner<CellInput, ColumnKey>>,
    mut receiver: mpsc::Receiver<PatternedColumnWork<ColumnKey>>,
    cancellation: CancellationToken,
) {
    loop {
        let work = tokio::select! {
            biased;
            () = cancellation.cancelled() => break,
            work = receiver.recv() => match work {
                Some(work) => work,
                None => break,
            },
        };
        let Some(inner) = inner.upgrade() else {
            break;
        };
        match work {
            PatternedColumnWork::Measurements(batch) => {
                apply_measurements(&inner, &batch);
                #[cfg(feature = "test-introspection")]
                {
                    let _ = inner.processed_measurement_batches.fetch_update(
                        Ordering::AcqRel,
                        Ordering::Acquire,
                        |current| current.checked_add(1),
                    );
                    inner.processed_measurement_batches_changed.notify_waiters();
                }
            }
        }
    }
}

fn apply_measurements<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    inner: &Arc<PatternedColumnInner<CellInput, ColumnKey>>,
    batch: &ColumnMeasurementBatch<ColumnKey>,
) {
    let mutation_guard = inner.mutation.lock();
    let old = inner.snapshot.load_full();
    if !batch.origin().matches(old.revisions) {
        return;
    }
    let pattern_len = old.classes.len();
    let Ok(pattern_len_u64) = u64::try_from(pattern_len) else {
        return;
    };
    let mut folded = rustc_hash::FxHashMap::<usize, f64>::default();
    for measurement in batch.measurements() {
        if measurement.index >= old.count {
            continue;
        }
        let Ok(slot) = usize::try_from(measurement.index.get() % pattern_len_u64) else {
            continue;
        };
        let Some(class) = old.classes.get(slot) else {
            continue;
        };
        if (class.key)(measurement.index) != measurement.key {
            continue;
        }
        if !matches!(class.width.kind(), ColumnWidthKind::Intrinsic { .. }) {
            continue;
        }
        folded
            .entry(slot)
            .and_modify(|extent| *extent = extent.max(measurement.extent))
            .or_insert(measurement.extent);
    }
    if folded.is_empty() {
        return;
    }

    let mut intrinsic = old.intrinsic.to_vec();
    let mut changed = false;
    for (slot, extent) in folded {
        let ColumnWidthKind::Intrinsic { min, max } = old.classes[slot].width.kind() else {
            continue;
        };
        let extent = canonical_column_extent(extent.clamp(min, max));
        let previous = intrinsic[slot].unwrap_or_else(|| canonical_column_extent(min));
        if extent > previous {
            intrinsic[slot] = Some(extent);
            changed = true;
        }
    }
    if !changed {
        return;
    }
    let Some(next_metrics) = old.revisions.metrics.checked_add(1) else {
        return;
    };
    let mut revisions = old.revisions;
    revisions.metrics = next_metrics;
    let Ok(snapshot) = build_snapshot(
        old.count,
        Arc::clone(&old.classes),
        intrinsic.into(),
        revisions,
        #[cfg(feature = "test-introspection")]
        Arc::clone(&old.descriptor_projections),
    ) else {
        return;
    };
    let mut sequence = inner.sequence.lock();
    let Some(next_sequence) = sequence.checked_add(1) else {
        return;
    };
    inner.snapshot.store(snapshot);
    *sequence = next_sequence;
    drop(sequence);
    let Ok(range) = AxisRange::new(TableIndex::ZERO, old.count) else {
        return;
    };
    let change = TableChangeSet::Columns(ColumnChangeSet {
        sequence: next_sequence,
        revisions,
        kind: ColumnChangeKind::Metrics(smallvec::smallvec![range]),
        metric_damage: Some(ColumnMetricDamage::All),
    });
    inner.changes.publish_after_unlock(change, mutation_guard);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periodic_direct_inverse_roundtrips_every_pattern_boundary() {
        let metrics = PeriodicColumnMetrics::new(
            TableIndex::new(257),
            Arc::from([7.5, 31.25, 11.0, 80.5, 3.75]),
        )
        .unwrap();
        for anchor_index in (0..257_u64).step_by(17) {
            let anchor_extent = metrics.extents
                [usize::try_from(anchor_index % metrics.extents.len() as u64).unwrap()];
            let anchor =
                AxisPosition::new(TableIndex::new(anchor_index), anchor_extent / 3.0).unwrap();
            for target in (0..=257_u64).step_by(7) {
                let target = TableIndex::new(target);
                let delta = if target >= anchor.leading() {
                    metrics
                        .range_extent(
                            AxisRange::new(anchor.leading(), target).expect("forward range"),
                        )
                        .unwrap()
                        - anchor.intra_cell()
                } else {
                    -metrics
                        .range_extent(
                            AxisRange::new(target, anchor.leading()).expect("backward range"),
                        )
                        .unwrap()
                        - anchor.intra_cell()
                };
                let moved = metrics.advance(anchor, delta).unwrap();
                assert_eq!(
                    moved.leading(),
                    target,
                    "anchor={anchor:?} delta={delta} moved={moved:?}"
                );
                assert!(moved.intra_cell().abs() < 1e-9);
            }
        }
    }
}
