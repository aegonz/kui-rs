//! Immutable, sparse per-axis metric snapshots.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;

use super::logical::{AxisGeometryError, AxisPosition, AxisRange, TableIndex};
use super::radix_extent::{SparseExtentEntry, SparseRadix};

static NEXT_LINEAGE: AtomicU64 = AtomicU64::new(1);

/// Immutable exact geometry for an axis whose logical size may be unbounded by
/// addressable memory.
///
/// Implementations must answer half-open range queries without work
/// proportional to [`Self::count`]. Point extents are deliberately derived
/// from singleton ranges, leaving one exact source of geometric truth. KUI
/// validates every returned distance, so malformed provider output is reported
/// as [`AxisGeometryError`] rather than entering layout arithmetic.
pub trait AxisExtentProvider: fmt::Debug + Send + Sync + 'static {
    /// Exact number of logical cells on this axis.
    fn count(&self) -> TableIndex;

    /// Correctly rounded canonical extent of the supplied half-open range.
    ///
    /// Results must be deterministic and correctly rounded from the provider's
    /// canonical extents for exactly this range. Consumers must not reconstruct
    /// a range by querying partitions and reassociating their rounded `f64`
    /// answers: arbitrary split additivity is mathematically impossible once
    /// exact totals exceed `f64` precision. KUI validates individual answers
    /// but cannot generally detect a provider that violates canonical-range
    /// determinism.
    fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError>;

    /// Optional exact inverse geometry for providers with a bounded direct
    /// index (for example, a finite repeating pattern). Returning `None`
    /// delegates to KUI's generic monotonic search; returning `Some` must
    /// preserve the same anchored coordinate and clamping contract as
    /// [`AxisExtentSnapshot::advance`].
    fn advance_position(
        &self,
        _position: AxisPosition,
        _delta: f64,
    ) -> Option<Result<AxisPosition, AxisGeometryError>> {
        None
    }

    /// Provider-specific work used to answer a metric query.
    ///
    /// The default represents one bounded provider lookup. Implementations
    /// with an internal search structure may return their actual visit count.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn metric_nodes_visited(&self, _range: AxisRange) -> usize {
        1
    }
}

#[derive(Clone)]
pub struct AxisExtents {
    current: Arc<ArcSwap<AxisExtentState>>,
}

impl fmt::Debug for AxisExtents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let snapshot = self.snapshot();
        f.debug_struct("AxisExtents")
            .field("lineage", &snapshot.state.lineage)
            .field("count", &snapshot.state.count)
            .field("version", &snapshot.state.version)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub struct AxisExtentSnapshot {
    state: Arc<AxisExtentState>,
    // A derived snapshot may only replace this exact published ancestor. The
    // ancestor is preserved across a chain of unpublished updates.
    publish_parent: Option<Arc<AxisExtentState>>,
}

#[derive(Clone, Debug)]
enum AxisExtentKind {
    Uniform {
        size: f64,
    },
    Estimated {
        estimate: f64,
        corrections: SparseRadix,
    },
    SourceBacked {
        fallback: f64,
        index: Arc<SourceExtentIndex>,
        corrections: SparseRadix,
    },
    ProviderBacked {
        provider: Arc<dyn AxisExtentProvider>,
        corrections: SparseRadix,
    },
}

#[derive(Clone, Debug)]
struct SourceExtentIndex {
    blocks: Arc<[IndexedExtentBlock]>,
    block_prefix_corrections: Arc<[f64]>,
}

#[derive(Clone, Debug)]
struct IndexedExtentBlock {
    start: TableIndex,
    end_exclusive: TableIndex,
    extents: Arc<[f64]>,
    local_prefix_totals: Arc<[f64]>,
}

#[derive(Clone, Debug)]
struct AxisExtentState {
    lineage: u64,
    count: TableIndex,
    version: u64,
    kind: AxisExtentKind,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    range_sum_queries: Arc<AtomicU64>,
}

#[derive(Clone, Debug)]
pub struct AxisExtentBlock {
    pub start: TableIndex,
    pub extents: Arc<[f64]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisMeasurement {
    pub index: TableIndex,
    pub extent: f64,
}

#[derive(Clone, Debug)]
pub struct AxisMetricUpdate {
    pub extents: AxisExtentSnapshot,
    pub corrected_anchor: AxisPosition,
    pub anchor_prefix_delta: f64,
    pub changed: Option<AxisRange>,
}

impl AxisExtents {
    pub fn uniform(count: TableIndex, size: f64) -> Result<Self, AxisGeometryError> {
        validate_positive_extent(size)?;
        Self::from_kind(count, AxisExtentKind::Uniform { size })
    }

    pub fn estimated(count: TableIndex, estimate: f64) -> Result<Self, AxisGeometryError> {
        validate_positive_extent(estimate)?;
        Self::from_kind(
            count,
            AxisExtentKind::Estimated {
                estimate,
                corrections: SparseRadix::default(),
            },
        )
    }

    pub fn source_backed(
        count: TableIndex,
        fallback: f64,
        blocks: Arc<[AxisExtentBlock]>,
    ) -> Result<Self, AxisGeometryError> {
        validate_positive_extent(fallback)?;
        let index = Arc::new(SourceExtentIndex::new(count, fallback, &blocks)?);
        Self::from_kind(
            count,
            AxisExtentKind::SourceBacked {
                fallback,
                index,
                corrections: SparseRadix::default(),
            },
        )
    }

    /// Creates an exact provider-backed axis in constant work and storage.
    ///
    /// Provider geometry is validated lazily at the point/range query where it
    /// is consumed; construction never enumerates the logical count.
    pub fn provider_backed(
        provider: Arc<dyn AxisExtentProvider>,
    ) -> Result<Self, AxisGeometryError> {
        let count = provider.count();
        Self::from_kind(
            count,
            AxisExtentKind::ProviderBacked {
                provider,
                corrections: SparseRadix::default(),
            },
        )
    }

    fn from_kind(count: TableIndex, kind: AxisExtentKind) -> Result<Self, AxisGeometryError> {
        let lineage = NEXT_LINEAGE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1).filter(|next| *next != 0)
            })
            .map_err(|_| AxisGeometryError::IndexOverflow)?;
        let state = AxisExtentState {
            lineage,
            count,
            version: 0,
            kind,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            range_sum_queries: Arc::new(AtomicU64::new(0)),
        };
        Ok(Self {
            current: Arc::new(ArcSwap::from_pointee(state)),
        })
    }

    pub fn snapshot(&self) -> AxisExtentSnapshot {
        AxisExtentSnapshot {
            state: self.current.load_full(),
            publish_parent: None,
        }
    }

    pub fn publish(&self, snapshot: AxisExtentSnapshot) -> Result<(), AxisGeometryError> {
        loop {
            let current = self.current.load_full();
            if snapshot.state.lineage != current.lineage {
                return Err(AxisGeometryError::LineageMismatch);
            }
            if snapshot.state.count != current.count {
                return Err(AxisGeometryError::CountMismatch);
            }
            if snapshot.state.version <= current.version {
                return Err(AxisGeometryError::StaleSnapshot);
            }
            let Some(expected_parent) = snapshot.publish_parent.as_ref() else {
                return Err(AxisGeometryError::StaleSnapshot);
            };
            if !Arc::ptr_eq(&current, expected_parent) {
                return Err(AxisGeometryError::StaleSnapshot);
            }

            let previous = self
                .current
                .compare_and_swap(&current, Arc::clone(&snapshot.state));
            if Arc::ptr_eq(&previous, &current) {
                return Ok(());
            }
        }
    }

    pub(crate) fn accepts_measurements(&self) -> bool {
        self.snapshot().accepts_measurements()
    }
}

impl AxisExtentSnapshot {
    pub fn count(&self) -> TableIndex {
        self.state.count
    }

    pub fn version(&self) -> u64 {
        self.state.version
    }

    /// Stable owner lineage for this immutable metric family.
    ///
    /// Versions may advance within one lineage as sparse measurements publish;
    /// a different lineage means anchored positions must not be compared as
    /// one continuous motion history.
    pub fn lineage(&self) -> u64 {
        self.state.lineage
    }

    /// Returns whether two snapshots share the identical immutable metric
    /// state, including lineage and version.
    ///
    /// This is state identity, not geometric equality: independently created
    /// snapshots may describe equal extents while returning `false` here.
    pub fn same_state(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    /// Return the canonical cell extent when this lineage is exactly uniform.
    /// Compound virtualizers use this to preserve the constant-time inverse
    /// geometry path when projecting a contiguous segment.
    #[must_use]
    pub fn uniform_extent(&self) -> Option<f64> {
        match &self.state.kind {
            AxisExtentKind::Uniform { size } => Some(*size),
            AxisExtentKind::Estimated { .. }
            | AxisExtentKind::SourceBacked { .. }
            | AxisExtentKind::ProviderBacked { .. } => None,
        }
    }

    /// Number of exact half-open range-sum queries issued against this metric
    /// lineage. The counter is introspection-only and shared by immutable
    /// snapshots in the lineage, so reading it neither mutates geometry nor
    /// adds production storage or frame-path work.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub fn range_sum_query_count(&self) -> u64 {
        self.state.range_sum_queries.load(Ordering::Relaxed)
    }

    pub fn extent_at(&self, index: TableIndex) -> Result<f64, AxisGeometryError> {
        if index >= self.state.count {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        let base = self.base_extent_at(index)?;
        let correction = self.corrections().map_or(0.0, |tree| {
            tree.entry(index).map_or(0.0, |entry| entry.delta)
        });
        let extent = base + correction;
        if !extent.is_finite() || extent <= 0.0 {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        Ok(extent)
    }

    /// Return the exact summed extent for a validated half-open logical range.
    /// Query work follows the snapshot's sparse metric structure rather than
    /// the logical length of `range`.
    pub fn extent_for_range(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
        self.range_extent(range.start(), range.end_exclusive())
    }

    pub fn normalize(&self, position: AxisPosition) -> Result<AxisPosition, AxisGeometryError> {
        let count = self.state.count;
        if count == TableIndex::ZERO {
            return if position == AxisPosition::START {
                Ok(position)
            } else {
                Err(AxisGeometryError::IndexOutOfBounds)
            };
        }
        if position.leading() > count {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        if position.leading() == count {
            return if position.intra_cell() == 0.0 {
                Ok(position)
            } else {
                Err(AxisGeometryError::IndexOutOfBounds)
            };
        }

        let extent = self.extent_at(position.leading())?;
        if position.intra_cell() < extent {
            return Ok(position);
        }
        if position.intra_cell() == extent {
            return AxisPosition::new(position.leading().checked_add(1)?, 0.0);
        }
        let cell_start = AxisPosition::new(position.leading(), 0.0)?;
        self.advance_normalized(cell_start, position.intra_cell())
    }

    pub fn advance(
        &self,
        position: AxisPosition,
        delta: f64,
    ) -> Result<AxisPosition, AxisGeometryError> {
        if !delta.is_finite() {
            return Err(AxisGeometryError::NonFiniteOffset);
        }
        let position = self.normalize(position)?;
        self.advance_normalized(position, delta)
    }

    /// Use a constant- or provider-bounded inverse path when this metric
    /// lineage exposes one. `None` means callers must use [`Self::advance`]'s
    /// generic monotonic fallback.
    pub fn try_advance_direct(
        &self,
        position: AxisPosition,
        delta: f64,
    ) -> Option<Result<AxisPosition, AxisGeometryError>> {
        if !delta.is_finite() {
            return Some(Err(AxisGeometryError::NonFiniteOffset));
        }
        let position = match self.normalize(position) {
            Ok(position) => position,
            Err(error) => return Some(Err(error)),
        };
        self.advance_direct_normalized(position, delta)
    }

    fn advance_normalized(
        &self,
        position: AxisPosition,
        delta: f64,
    ) -> Result<AxisPosition, AxisGeometryError> {
        let count = self.state.count;
        if count == TableIndex::ZERO {
            return Ok(AxisPosition::START);
        }

        if position.leading() < count {
            let extent = self.extent_at(position.leading())?;
            let local = position.intra_cell() + delta;
            if local.is_finite() && local >= 0.0 && local < extent {
                return AxisPosition::new(position.leading(), local);
            }
            if local == extent {
                return AxisPosition::new(position.leading().checked_add(1)?, 0.0);
            }
        }

        if let Some(position) = self.advance_direct_normalized(position, delta) {
            return position;
        }

        let start_offset = self.relative_offset_normalized(position, TableIndex::ZERO)?;
        if delta <= start_offset {
            return Ok(AxisPosition::START);
        }
        let end_offset = self.relative_offset_normalized(position, count)?;
        if delta >= end_offset {
            return AxisPosition::new(count, 0.0);
        }

        let mut low = 0_u64;
        let mut high = count.get();
        while low < high {
            let span = high - low;
            let middle = low + span / 2 + span % 2;
            let offset = self.relative_offset_normalized(position, TableIndex::new(middle))?;
            if offset <= delta {
                low = middle;
            } else {
                high = middle - 1;
            }
        }

        if low == count.get() {
            return AxisPosition::new(count, 0.0);
        }
        let leading = TableIndex::new(low);
        let edge = self.relative_offset_normalized(position, leading)?;
        let intra_cell = delta - edge;
        if !intra_cell.is_finite() || intra_cell < 0.0 {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        let extent = self.extent_at(leading)?;
        if intra_cell == extent {
            return AxisPosition::new(leading.checked_add(1)?, 0.0);
        }
        if intra_cell > extent {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        AxisPosition::new(leading, intra_cell)
    }

    fn advance_direct_normalized(
        &self,
        position: AxisPosition,
        delta: f64,
    ) -> Option<Result<AxisPosition, AxisGeometryError>> {
        match &self.state.kind {
            AxisExtentKind::Uniform { size } => {
                Some(advance_uniform(position, delta, self.state.count, *size))
            }
            AxisExtentKind::Estimated { estimate, .. } => {
                self.try_advance_from_nominal(position, delta, *estimate)
            }
            AxisExtentKind::SourceBacked { fallback, .. } => {
                self.try_advance_from_nominal(position, delta, *fallback)
            }
            AxisExtentKind::ProviderBacked {
                provider,
                corrections,
            } if corrections.is_empty() => provider
                .advance_position(position, delta)
                .map(|position| position.and_then(|position| self.normalize(position))),
            AxisExtentKind::ProviderBacked { .. } => None,
        }
    }

    fn try_advance_from_nominal(
        &self,
        position: AxisPosition,
        delta: f64,
        nominal: f64,
    ) -> Option<Result<AxisPosition, AxisGeometryError>> {
        const MAX_CORRECTIONS: usize = 8;
        let mut candidate = match advance_uniform(position, delta, self.state.count, nominal) {
            Ok(candidate) => candidate,
            Err(error) => return Some(Err(error)),
        };
        for _ in 0..MAX_CORRECTIONS {
            let edge = match self.relative_offset_normalized(position, candidate.leading()) {
                Ok(edge) => edge,
                Err(error) => return Some(Err(error)),
            };
            let intra_cell = delta - edge;
            if !intra_cell.is_finite() {
                return Some(Err(AxisGeometryError::UnrepresentableDistance));
            }
            if candidate.leading() == self.state.count {
                if intra_cell >= 0.0 {
                    return Some(AxisPosition::new(self.state.count, 0.0));
                }
            } else {
                let extent = match self.extent_at(candidate.leading()) {
                    Ok(extent) => extent,
                    Err(error) => return Some(Err(error)),
                };
                let boundary_tolerance =
                    f64::EPSILON * (delta.abs() + edge.abs() + extent.abs()).max(1.0) * 8.0;
                if intra_cell.abs() <= boundary_tolerance {
                    return Some(AxisPosition::new(candidate.leading(), 0.0));
                }
                if (intra_cell - extent).abs() <= boundary_tolerance {
                    return Some(
                        candidate
                            .leading()
                            .checked_add(1)
                            .and_then(|leading| AxisPosition::new(leading, 0.0)),
                    );
                }
                if (0.0..extent).contains(&intra_cell) {
                    return Some(AxisPosition::new(candidate.leading(), intra_cell));
                }
            }
            if candidate.leading() == TableIndex::ZERO && intra_cell <= 0.0 {
                return Some(Ok(AxisPosition::START));
            }

            let adjustment = if intra_cell > 0.0 {
                ((intra_cell / nominal).floor() as u64).max(1) as i128
            } else {
                -(((-intra_cell / nominal).ceil() as u64).max(1) as i128)
            };
            let next = i128::from(candidate.leading().get()) + adjustment;
            candidate = if next <= 0 {
                AxisPosition::START
            } else if next >= i128::from(self.state.count.get()) {
                match AxisPosition::new(self.state.count, 0.0) {
                    Ok(candidate) => candidate,
                    Err(error) => return Some(Err(error)),
                }
            } else {
                match AxisPosition::new(TableIndex::new(next as u64), 0.0) {
                    Ok(candidate) => candidate,
                    Err(error) => return Some(Err(error)),
                }
            };
        }
        None
    }

    pub fn relative_offset(
        &self,
        anchor: AxisPosition,
        index: TableIndex,
    ) -> Result<f64, AxisGeometryError> {
        let anchor = self.normalize(anchor)?;
        self.relative_offset_normalized(anchor, index)
    }

    fn relative_offset_normalized(
        &self,
        anchor: AxisPosition,
        index: TableIndex,
    ) -> Result<f64, AxisGeometryError> {
        if index > self.state.count {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        let distance = if index >= anchor.leading() {
            self.range_extent(anchor.leading(), index)? - anchor.intra_cell()
        } else {
            -self.range_extent(index, anchor.leading())? - anchor.intra_cell()
        };
        checked_distance(distance)
    }

    pub fn estimated_total(&self) -> Result<f64, AxisGeometryError> {
        let logical_count = self.state.count.get() as f64;
        let total = match &self.state.kind {
            AxisExtentKind::Uniform { size } => *size * logical_count,
            AxisExtentKind::Estimated {
                estimate,
                corrections,
            } => *estimate * logical_count + corrections.prefix_delta(self.state.count),
            AxisExtentKind::SourceBacked {
                fallback,
                index,
                corrections,
            } => {
                *fallback * logical_count
                    + index.range_correction(*fallback, TableIndex::ZERO, self.state.count)?
                    + corrections.prefix_delta(self.state.count)
            }
            AxisExtentKind::ProviderBacked {
                provider,
                corrections,
            } => {
                if self.state.count == TableIndex::ZERO {
                    0.0
                } else {
                    let range = AxisRange::new(TableIndex::ZERO, self.state.count)?;
                    let base = provider.range_extent(range)?;
                    validate_positive_extent(base)?;
                    let corrected = base + corrections.prefix_delta(self.state.count);
                    validate_positive_extent(corrected)?;
                    corrected
                }
            }
        };
        if total < 0.0 {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        checked_distance(total)
    }

    pub fn scroll_fraction(
        &self,
        position: AxisPosition,
        viewport_extent: f64,
    ) -> Result<f64, AxisGeometryError> {
        validate_nonnegative_extent(viewport_extent)?;
        if self.state.count == TableIndex::ZERO {
            return Ok(0.0);
        }
        let position = self.normalize(position)?;
        let total = self.estimated_total()?;
        let scrollable = (total - viewport_extent).max(0.0);
        if scrollable == 0.0 {
            return Ok(0.0);
        }
        let global =
            self.range_extent(TableIndex::ZERO, position.leading())? + position.intra_cell();
        checked_distance(global).map(|offset| (offset / scrollable).clamp(0.0, 1.0))
    }

    pub fn position_at_scroll_fraction(
        &self,
        fraction: f64,
        viewport_extent: f64,
    ) -> Result<AxisPosition, AxisGeometryError> {
        if !fraction.is_finite() {
            return Err(AxisGeometryError::NonFiniteOffset);
        }
        validate_nonnegative_extent(viewport_extent)?;
        if self.state.count == TableIndex::ZERO {
            return Ok(AxisPosition::START);
        }
        let total = self.estimated_total()?;
        let scrollable = (total - viewport_extent).max(0.0);
        if scrollable == 0.0 {
            return Ok(AxisPosition::START);
        }
        let fraction = fraction.clamp(0.0, 1.0);
        if fraction == 1.0 {
            return self.advance(AxisPosition::new(self.state.count, 0.0)?, -viewport_extent);
        }
        self.advance(AxisPosition::START, fraction * scrollable)
    }

    /// Actual metric query work required to inspect corrections intersecting
    /// `range`. The caller owns aggregation, keeping diagnostics per-grid even
    /// when snapshots are shared by several retained grids.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub fn metric_nodes_visited_for_range(&self, range: AxisRange) -> usize {
        if range.end_exclusive() > self.state.count {
            return 0;
        }
        match &self.state.kind {
            AxisExtentKind::Uniform { .. } => 1,
            AxisExtentKind::Estimated { corrections, .. } => {
                corrections
                    .range_delta_with_visits(range.start(), range.end_exclusive())
                    .1
            }
            AxisExtentKind::SourceBacked {
                fallback,
                index,
                corrections,
            } => {
                let Ok((_, index_work)) = index.range_correction_query::<true>(
                    *fallback,
                    range.start(),
                    range.end_exclusive(),
                ) else {
                    return 0;
                };
                index_work.saturating_add(
                    corrections
                        .range_delta_with_visits(range.start(), range.end_exclusive())
                        .1,
                )
            }
            AxisExtentKind::ProviderBacked {
                provider,
                corrections,
            } => provider.metric_nodes_visited(range).saturating_add(
                corrections
                    .range_delta_with_visits(range.start(), range.end_exclusive())
                    .1,
            ),
        }
    }

    pub fn applying_measurements(
        &self,
        anchor: AxisPosition,
        measurements: &[AxisMeasurement],
    ) -> Result<AxisMetricUpdate, AxisGeometryError> {
        let anchor = self.normalize(anchor)?;
        let mut seen = BTreeSet::new();
        for measurement in measurements {
            if measurement.index >= self.state.count {
                return Err(AxisGeometryError::IndexOutOfBounds);
            }
            validate_positive_extent(measurement.extent)?;
            if !seen.insert(measurement.index) {
                return Err(AxisGeometryError::InvalidRange);
            }
        }

        if measurements.is_empty() || matches!(self.state.kind, AxisExtentKind::Uniform { .. }) {
            return Ok(AxisMetricUpdate {
                extents: self.clone(),
                corrected_anchor: anchor,
                anchor_prefix_delta: 0.0,
                changed: None,
            });
        }

        let mut kind = self.state.kind.clone();
        let mut anchor_prefix_delta = 0.0;
        let mut first_changed = self.state.count;
        let mut last_changed = TableIndex::ZERO;
        for measurement in measurements {
            let old_extent = self.extent_at(measurement.index)?;
            let base_extent = self.base_extent_at(measurement.index)?;
            let correction = measurement.extent - base_extent;
            let reconstructed = base_extent + correction;
            let reconstruction_error = (reconstructed - measurement.extent).abs();
            if !correction.is_finite()
                || !reconstructed.is_finite()
                || reconstructed <= 0.0
                || reconstruction_error > measurement.extent.abs() * 1e-12
            {
                return Err(AxisGeometryError::UnrepresentableDistance);
            }
            if let AxisExtentKind::Estimated { corrections, .. }
            | AxisExtentKind::SourceBacked { corrections, .. }
            | AxisExtentKind::ProviderBacked { corrections, .. } = &mut kind
            {
                *corrections = corrections
                    .clone()
                    .with_entry(measurement.index, SparseExtentEntry::measured(correction));
            }
            if measurement.index < anchor.leading() {
                anchor_prefix_delta += measurement.extent - old_extent;
                checked_distance(anchor_prefix_delta)?;
            }
            first_changed = first_changed.min(measurement.index);
            last_changed = last_changed.max(measurement.index);
        }

        let state = Arc::new(AxisExtentState {
            lineage: self.state.lineage,
            count: self.state.count,
            version: self
                .state
                .version
                .checked_add(1)
                .ok_or(AxisGeometryError::IndexOverflow)?,
            kind,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            range_sum_queries: Arc::clone(&self.state.range_sum_queries),
        });
        let publish_parent = Some(
            self.publish_parent
                .clone()
                .unwrap_or_else(|| Arc::clone(&self.state)),
        );
        let extents = AxisExtentSnapshot {
            state,
            publish_parent,
        };
        let corrected_anchor = extents.normalize(anchor)?;
        let changed = Some(AxisRange::new(first_changed, last_changed.checked_add(1)?)?);
        Ok(AxisMetricUpdate {
            extents,
            corrected_anchor,
            anchor_prefix_delta,
            changed,
        })
    }

    pub(crate) fn accepts_measurements(&self) -> bool {
        !matches!(self.state.kind, AxisExtentKind::Uniform { .. })
    }

    pub(crate) fn is_measured(&self, index: TableIndex) -> bool {
        if index >= self.state.count {
            return false;
        }
        match &self.state.kind {
            AxisExtentKind::Uniform { .. } => true,
            AxisExtentKind::Estimated { corrections, .. } => {
                corrections.entry(index).is_some_and(|entry| entry.measured)
            }
            AxisExtentKind::SourceBacked {
                index: source,
                corrections,
                ..
            } => {
                source.block_containing(index).is_some()
                    || corrections.entry(index).is_some_and(|entry| entry.measured)
            }
            AxisExtentKind::ProviderBacked { .. } => true,
        }
    }

    fn base_extent_at(&self, index: TableIndex) -> Result<f64, AxisGeometryError> {
        if index >= self.state.count {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        Ok(match &self.state.kind {
            AxisExtentKind::Uniform { size } => *size,
            AxisExtentKind::Estimated { estimate, .. } => *estimate,
            AxisExtentKind::SourceBacked {
                fallback,
                index: source,
                ..
            } => source.extent_at(index).unwrap_or(*fallback),
            AxisExtentKind::ProviderBacked { provider, .. } => {
                let range = AxisRange::new(index, index.checked_add(1)?)?;
                let extent = provider.range_extent(range)?;
                validate_positive_extent(extent)?;
                extent
            }
        })
    }

    fn corrections(&self) -> Option<&SparseRadix> {
        match &self.state.kind {
            AxisExtentKind::Uniform { .. } => None,
            AxisExtentKind::Estimated { corrections, .. }
            | AxisExtentKind::SourceBacked { corrections, .. }
            | AxisExtentKind::ProviderBacked { corrections, .. } => Some(corrections),
        }
    }

    fn range_extent(
        &self,
        start: TableIndex,
        end_exclusive: TableIndex,
    ) -> Result<f64, AxisGeometryError> {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.state
            .range_sum_queries
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .unwrap_or_else(|_| panic!("axis range-sum query counter exhausted"));
        if end_exclusive < start || end_exclusive > self.state.count {
            return Err(AxisGeometryError::InvalidRange);
        }
        if start == end_exclusive {
            return Ok(0.0);
        }
        let logical_count = (end_exclusive.get() - start.get()) as f64;
        let total = match &self.state.kind {
            AxisExtentKind::Uniform { size } => *size * logical_count,
            AxisExtentKind::Estimated {
                estimate,
                corrections,
            } => *estimate * logical_count + corrections.range_delta(start, end_exclusive),
            AxisExtentKind::SourceBacked {
                fallback,
                index,
                corrections,
            } => {
                *fallback * logical_count
                    + index.range_correction(*fallback, start, end_exclusive)?
                    + corrections.range_delta(start, end_exclusive)
            }
            AxisExtentKind::ProviderBacked {
                provider,
                corrections,
            } => {
                let range = AxisRange::new(start, end_exclusive)?;
                let base = provider.range_extent(range)?;
                validate_positive_extent(base)?;
                let corrected = base + corrections.range_delta(start, end_exclusive);
                validate_positive_extent(corrected)?;
                corrected
            }
        };
        if total < 0.0 {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        checked_distance(total)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub fn sparse_node_count(&self) -> usize {
        self.corrections().map_or(1, SparseRadix::node_count)
    }

    #[cfg(test)]
    fn measured_count(&self) -> u64 {
        self.corrections().map_or(0, SparseRadix::measured_count)
    }
}

fn advance_uniform(
    position: AxisPosition,
    delta: f64,
    count: TableIndex,
    size: f64,
) -> Result<AxisPosition, AxisGeometryError> {
    let local = position.intra_cell() + delta;
    if !local.is_finite() {
        return Err(AxisGeometryError::UnrepresentableDistance);
    }
    if local >= 0.0 {
        let steps = (local / size).floor() as u64;
        let remaining = count.get() - position.leading().get();
        if steps >= remaining {
            return AxisPosition::new(count, 0.0);
        }
        let mut leading = position.leading().checked_add(steps)?;
        let mut intra_cell = local - steps as f64 * size;
        if intra_cell >= size {
            leading = leading.checked_add(1)?;
            intra_cell = 0.0;
        }
        if !intra_cell.is_finite() || intra_cell < 0.0 || intra_cell >= size {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        return AxisPosition::new(leading, intra_cell);
    }

    let steps = ((-local) / size).ceil() as u64;
    if steps > position.leading().get() {
        return Ok(AxisPosition::START);
    }
    let leading = TableIndex::new(position.leading().get() - steps);
    let intra_cell = local + steps as f64 * size;
    if !intra_cell.is_finite() || intra_cell < 0.0 || intra_cell >= size {
        return Err(AxisGeometryError::UnrepresentableDistance);
    }
    AxisPosition::new(leading, intra_cell)
}

impl SourceExtentIndex {
    fn new(
        count: TableIndex,
        fallback: f64,
        blocks: &[AxisExtentBlock],
    ) -> Result<Self, AxisGeometryError> {
        let mut indexed = Vec::with_capacity(blocks.len());
        let mut block_prefix_corrections = Vec::with_capacity(blocks.len() + 1);
        block_prefix_corrections.push(0.0);
        let mut previous_end = TableIndex::ZERO;

        for (position, block) in blocks.iter().enumerate() {
            if block.extents.is_empty() {
                return Err(AxisGeometryError::InvalidExtentBlock);
            }
            if position > 0 && block.start < previous_end {
                return Err(AxisGeometryError::OverlappingExtentBlocks);
            }
            let length =
                u64::try_from(block.extents.len()).map_err(|_| AxisGeometryError::IndexOverflow)?;
            let end_exclusive = block.start.checked_add(length)?;
            if block.start >= count || end_exclusive > count {
                return Err(AxisGeometryError::InvalidExtentBlock);
            }

            let mut local_prefix_totals = Vec::with_capacity(block.extents.len() + 1);
            local_prefix_totals.push(0.0);
            for extent in block.extents.iter().copied() {
                validate_positive_extent(extent)?;
                let next = local_prefix_totals.last().copied().unwrap_or(0.0) + extent;
                local_prefix_totals.push(checked_distance(next)?);
            }
            let actual_total = local_prefix_totals.last().copied().unwrap_or(0.0);
            let correction = actual_total - fallback * length as f64;
            let aggregate = block_prefix_corrections.last().copied().unwrap_or(0.0) + correction;
            block_prefix_corrections.push(checked_distance(aggregate)?);
            indexed.push(IndexedExtentBlock {
                start: block.start,
                end_exclusive,
                extents: Arc::clone(&block.extents),
                local_prefix_totals: local_prefix_totals.into(),
            });
            previous_end = end_exclusive;
        }

        Ok(Self {
            blocks: indexed.into(),
            block_prefix_corrections: block_prefix_corrections.into(),
        })
    }

    fn block_containing(&self, index: TableIndex) -> Option<&IndexedExtentBlock> {
        let after = self.blocks.partition_point(|block| block.start <= index);
        let block = after.checked_sub(1).and_then(|i| self.blocks.get(i))?;
        (index < block.end_exclusive).then_some(block)
    }

    fn extent_at(&self, index: TableIndex) -> Option<f64> {
        let block = self.block_containing(index)?;
        let local = usize::try_from(index.get() - block.start.get()).ok()?;
        block.extents.get(local).copied()
    }

    fn range_correction(
        &self,
        fallback: f64,
        start: TableIndex,
        end_exclusive: TableIndex,
    ) -> Result<f64, AxisGeometryError> {
        self.range_correction_query::<false>(fallback, start, end_exclusive)
            .map(|(correction, _)| correction)
    }

    /// Run the canonical source-block range query and optionally count the
    /// exact index/block nodes it inspects. The const flag lets production
    /// geometry compile out diagnostic accounting while tests reuse the same
    /// search and arithmetic rather than maintaining a second approximation.
    fn range_correction_query<const COUNT_WORK: bool>(
        &self,
        fallback: f64,
        start: TableIndex,
        end_exclusive: TableIndex,
    ) -> Result<(f64, usize), AxisGeometryError> {
        if start == end_exclusive || self.blocks.is_empty() {
            return Ok((0.0, 0));
        }
        let (first, first_search_work) =
            self.partition_point_with_work::<COUNT_WORK>(|block| block.end_exclusive <= start);
        let (after_last, last_search_work) =
            self.partition_point_with_work::<COUNT_WORK>(|block| block.start < end_exclusive);
        let search_work = first_search_work.saturating_add(last_search_work);
        if first >= after_last {
            return Ok((0.0, search_work));
        }
        if first + 1 == after_last {
            let correction =
                self.block_segment_correction(fallback, &self.blocks[first], start, end_exclusive)?;
            return Ok((
                correction,
                search_work.saturating_add(usize::from(COUNT_WORK)),
            ));
        }

        let last = after_last - 1;
        let first_partial = self.block_segment_correction(
            fallback,
            &self.blocks[first],
            start,
            self.blocks[first].end_exclusive,
        )?;
        let middle = self.block_prefix_corrections[last] - self.block_prefix_corrections[first + 1];
        let last_partial = self.block_segment_correction(
            fallback,
            &self.blocks[last],
            self.blocks[last].start,
            end_exclusive,
        )?;
        let correction = checked_distance(first_partial + middle + last_partial)?;
        // Two boundary blocks plus the prefix aggregate are the only nodes
        // inspected after the binary searches, regardless of middle length.
        let boundary_work = usize::from(COUNT_WORK).saturating_mul(3);
        Ok((correction, search_work.saturating_add(boundary_work)))
    }

    fn partition_point_with_work<const COUNT_WORK: bool>(
        &self,
        mut predicate: impl FnMut(&IndexedExtentBlock) -> bool,
    ) -> (usize, usize) {
        let mut left = 0_usize;
        let mut right = self.blocks.len();
        let mut work = 0_usize;
        while left < right {
            let middle = left + (right - left) / 2;
            work = work.saturating_add(usize::from(COUNT_WORK));
            if predicate(&self.blocks[middle]) {
                left = middle + 1;
            } else {
                right = middle;
            }
        }
        (left, work)
    }

    fn block_segment_correction(
        &self,
        fallback: f64,
        block: &IndexedExtentBlock,
        start: TableIndex,
        end_exclusive: TableIndex,
    ) -> Result<f64, AxisGeometryError> {
        let bounded_start = start.max(block.start);
        let bounded_end = end_exclusive.min(block.end_exclusive);
        if bounded_start >= bounded_end {
            return Ok(0.0);
        }
        let local_start = usize::try_from(bounded_start.get() - block.start.get())
            .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
        let local_end = usize::try_from(bounded_end.get() - block.start.get())
            .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
        let actual = block.local_prefix_totals[local_end] - block.local_prefix_totals[local_start];
        let logical = (bounded_end.get() - bounded_start.get()) as f64;
        checked_distance(actual - fallback * logical)
    }
}

fn validate_positive_extent(extent: f64) -> Result<(), AxisGeometryError> {
    if !extent.is_finite() {
        return Err(AxisGeometryError::NonFiniteExtent);
    }
    if extent < 0.0 {
        return Err(AxisGeometryError::NegativeExtent);
    }
    if extent == 0.0 {
        return Err(AxisGeometryError::ZeroExtent);
    }
    Ok(())
}

fn validate_nonnegative_extent(extent: f64) -> Result<(), AxisGeometryError> {
    if !extent.is_finite() {
        return Err(AxisGeometryError::NonFiniteExtent);
    }
    if extent < 0.0 {
        return Err(AxisGeometryError::NegativeExtent);
    }
    Ok(())
}

fn checked_distance(distance: f64) -> Result<f64, AxisGeometryError> {
    distance
        .is_finite()
        .then_some(distance)
        .ok_or(AxisGeometryError::UnrepresentableDistance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct ConstantExtentProvider {
        count: TableIndex,
        extent: f64,
        range_queries: Arc<AtomicU64>,
        last_range_start: Arc<AtomicU64>,
        last_range_end: Arc<AtomicU64>,
    }

    impl ConstantExtentProvider {
        fn new(count: TableIndex, extent: f64) -> Self {
            Self {
                count,
                extent,
                range_queries: Arc::new(AtomicU64::new(0)),
                last_range_start: Arc::new(AtomicU64::new(0)),
                last_range_end: Arc::new(AtomicU64::new(0)),
            }
        }
    }

    impl AxisExtentProvider for ConstantExtentProvider {
        fn count(&self) -> TableIndex {
            self.count
        }

        fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
            self.range_queries.fetch_add(1, Ordering::Relaxed);
            self.last_range_start
                .store(range.start().get(), Ordering::Relaxed);
            self.last_range_end
                .store(range.end_exclusive().get(), Ordering::Relaxed);
            if range.end_exclusive() > self.count {
                return Err(AxisGeometryError::InvalidRange);
            }
            Ok(range.len() as f64 * self.extent)
        }

        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        fn metric_nodes_visited(&self, _range: AxisRange) -> usize {
            3
        }
    }

    #[derive(Debug)]
    struct SliceExtentProvider(Arc<[f64]>);

    impl AxisExtentProvider for SliceExtentProvider {
        fn count(&self) -> TableIndex {
            TableIndex::new(self.0.len() as u64)
        }

        fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
            let start = usize::try_from(range.start().get())
                .map_err(|_| AxisGeometryError::InvalidRange)?;
            let end = usize::try_from(range.end_exclusive().get())
                .map_err(|_| AxisGeometryError::InvalidRange)?;
            self.0
                .get(start..end)
                .ok_or(AxisGeometryError::InvalidRange)
                .map(|extents| extents.iter().sum())
        }
    }

    #[derive(Debug)]
    struct MalformedExtentProvider {
        count: TableIndex,
        range: Result<f64, AxisGeometryError>,
    }

    impl AxisExtentProvider for MalformedExtentProvider {
        fn count(&self) -> TableIndex {
            self.count
        }

        fn range_extent(&self, _range: AxisRange) -> Result<f64, AxisGeometryError> {
            self.range
        }
    }

    #[test]
    fn provider_backed_point_queries_are_singleton_ranges_and_construction_is_constant() {
        let provider = Arc::new(ConstantExtentProvider::new(TableIndex::new(u64::MAX), 0.5));
        let axis = AxisExtents::provider_backed(provider.clone()).unwrap();

        assert_eq!(provider.range_queries.load(Ordering::Relaxed), 0);
        assert_eq!(axis.snapshot().count(), TableIndex::new(u64::MAX));
        assert_eq!(
            axis.snapshot()
                .extent_at(TableIndex::new(u64::MAX - 1))
                .unwrap(),
            0.5
        );
        assert_eq!(provider.range_queries.load(Ordering::Relaxed), 1);
        assert_eq!(
            provider.last_range_start.load(Ordering::Relaxed),
            u64::MAX - 1
        );
        assert_eq!(provider.last_range_end.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(axis.snapshot().sparse_node_count(), 1);
    }

    #[test]
    fn provider_backed_zero_count_never_queries_provider_geometry() {
        let provider = Arc::new(ConstantExtentProvider::new(TableIndex::ZERO, 1.0));
        let axis = AxisExtents::provider_backed(provider.clone()).unwrap();
        let snapshot = axis.snapshot();
        assert_eq!(snapshot.count(), TableIndex::ZERO);
        assert_eq!(snapshot.estimated_total().unwrap(), 0.0);
        assert_eq!(
            snapshot.normalize(AxisPosition::START).unwrap(),
            AxisPosition::START
        );
        assert_eq!(provider.range_queries.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn provider_backed_deep_local_advance_and_window_preserve_u64_max_precision() {
        let axis = AxisExtents::provider_backed(Arc::new(ConstantExtentProvider::new(
            TableIndex::new(u64::MAX),
            0.5,
        )))
        .unwrap();
        let snapshot = axis.snapshot();
        let start = AxisPosition::new(TableIndex::new(u64::MAX - 10), 0.125).unwrap();

        assert_eq!(
            snapshot.advance(start, 2.0).unwrap(),
            AxisPosition::new(TableIndex::new(u64::MAX - 6), 0.125).unwrap()
        );
        assert_eq!(
            snapshot.advance(start, -2.0).unwrap(),
            AxisPosition::new(TableIndex::new(u64::MAX - 14), 0.125).unwrap()
        );

        let window = super::super::window::calculate_axis_window(
            &snapshot,
            super::super::window::AxisWindowRequest {
                position: AxisPosition::new(TableIndex::new(u64::MAX - 3), 0.25).unwrap(),
                viewport_extent: 2.0,
                overscan_before: 0.0,
                overscan_after: 0.0,
                predicted_before: 0.0,
                predicted_after: 0.0,
            },
        )
        .unwrap();
        assert_eq!(
            window.visible,
            AxisRange::from_u64(u64::MAX - 3, u64::MAX).unwrap()
        );
    }

    #[test]
    fn provider_backed_geometry_is_exact_for_ranges_advance_windows_and_fractions() {
        let axis = AxisExtents::provider_backed(Arc::new(SliceExtentProvider(
            vec![10.0, 20.0, 30.0, 40.0].into(),
        )))
        .unwrap();
        let snapshot = axis.snapshot();

        assert_eq!(snapshot.extent_at(TableIndex::new(1)).unwrap(), 20.0);
        assert_eq!(
            snapshot
                .relative_offset(AxisPosition::START, TableIndex::new(3))
                .unwrap(),
            60.0
        );
        assert_eq!(
            snapshot.advance(AxisPosition::START, 35.0).unwrap(),
            AxisPosition::new(TableIndex::new(2), 5.0).unwrap()
        );
        assert_eq!(
            snapshot
                .scroll_fraction(AxisPosition::new(TableIndex::new(2), 5.0).unwrap(), 20.0,)
                .unwrap(),
            0.4375
        );
        assert_eq!(
            snapshot.position_at_scroll_fraction(0.5, 20.0).unwrap(),
            AxisPosition::new(TableIndex::new(2), 10.0).unwrap()
        );

        let window = super::super::window::calculate_axis_window(
            &snapshot,
            super::super::window::AxisWindowRequest {
                position: AxisPosition::new(TableIndex::new(1), 5.0).unwrap(),
                viewport_extent: 30.0,
                overscan_before: 0.0,
                overscan_after: 0.0,
                predicted_before: 0.0,
                predicted_after: 0.0,
            },
        )
        .unwrap();
        assert_eq!(window.visible, AxisRange::from_u64(1, 3).unwrap());
    }

    #[test]
    fn public_range_query_preserves_exact_geometry_and_validates_bounds() {
        let axis = AxisExtents::source_backed(
            TableIndex::new(1_000_000),
            10.0,
            vec![AxisExtentBlock {
                start: TableIndex::new(500_000),
                extents: vec![20.0, 30.0].into(),
            }]
            .into(),
        )
        .unwrap();
        let snapshot = axis.snapshot();
        let range = AxisRange::from_u64(499_999, 500_003).unwrap();

        assert_eq!(snapshot.extent_for_range(range).unwrap(), 70.0);
        let work: usize = snapshot.metric_nodes_visited_for_range(range);
        assert!(work < 32);
        assert!(
            snapshot
                .extent_for_range(AxisRange::from_u64(999_999, 1_000_001).unwrap())
                .is_err(),
            "a public range view must not query beyond the snapshot count",
        );
    }

    #[test]
    fn source_backed_diagnostics_follow_bounded_canonical_query_work() {
        let blocks: Arc<[AxisExtentBlock]> = (0_u64..256)
            .map(|index| AxisExtentBlock {
                start: TableIndex::new(index * 2),
                extents: Arc::from([2.0]),
            })
            .collect::<Vec<_>>()
            .into();
        let snapshot = AxisExtents::source_backed(TableIndex::new(512), 1.0, blocks)
            .unwrap()
            .snapshot();
        let range = AxisRange::from_u64(0, 512).unwrap();

        assert_eq!(snapshot.extent_for_range(range).unwrap(), 768.0);
        let work = snapshot.metric_nodes_visited_for_range(range);
        assert!(
            work < 64,
            "diagnostics must report the canonical logarithmic block-index query, not all intersecting blocks: {work}",
        );
    }

    #[test]
    fn provider_range_seam_uses_one_canonical_query_for_deep_ranges() {
        let provider = Arc::new(ConstantExtentProvider::new(TableIndex::new(u64::MAX), 0.5));
        let snapshot = AxisExtents::provider_backed(provider.clone())
            .unwrap()
            .snapshot();
        let range = AxisRange::from_u64(u64::MAX - 10_000, u64::MAX).unwrap();

        assert_eq!(snapshot.extent_for_range(range).unwrap(), 5_000.0);
        assert_eq!(provider.range_queries.load(Ordering::Relaxed), 1);
        assert_eq!(
            snapshot.metric_nodes_visited_for_range(range),
            4,
            "provider work plus the immutable correction-tree query",
        );
    }

    #[test]
    fn diagnostic_range_seam_never_calls_provider_out_of_bounds() {
        let provider = Arc::new(ConstantExtentProvider::new(TableIndex::new(10), 1.0));
        let snapshot = AxisExtents::provider_backed(provider.clone())
            .unwrap()
            .snapshot();
        let invalid = AxisRange::from_u64(9, 11).unwrap();

        assert_eq!(snapshot.metric_nodes_visited_for_range(invalid), 0,);
        assert_eq!(provider.range_queries.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn provider_backed_geometry_rejects_every_malformed_result_precisely() {
        for (extent, expected) in [
            (f64::NAN, AxisGeometryError::NonFiniteExtent),
            (-1.0, AxisGeometryError::NegativeExtent),
            (0.0, AxisGeometryError::ZeroExtent),
        ] {
            let axis = AxisExtents::provider_backed(Arc::new(MalformedExtentProvider {
                count: TableIndex::new(2),
                range: Ok(extent),
            }))
            .unwrap();
            assert_eq!(axis.snapshot().extent_at(TableIndex::ZERO), Err(expected));
        }

        for (range, expected) in [
            (f64::INFINITY, AxisGeometryError::NonFiniteExtent),
            (-1.0, AxisGeometryError::NegativeExtent),
            (0.0, AxisGeometryError::ZeroExtent),
        ] {
            let axis = AxisExtents::provider_backed(Arc::new(MalformedExtentProvider {
                count: TableIndex::new(2),
                range: Ok(range),
            }))
            .unwrap();
            assert_eq!(
                axis.snapshot()
                    .relative_offset(AxisPosition::START, TableIndex::new(2)),
                Err(expected)
            );
        }

        let axis = AxisExtents::provider_backed(Arc::new(MalformedExtentProvider {
            count: TableIndex::new(2),
            range: Err(AxisGeometryError::CountMismatch),
        }))
        .unwrap();
        assert_eq!(
            axis.snapshot().extent_at(TableIndex::ZERO),
            Err(AxisGeometryError::CountMismatch)
        );
        let axis = AxisExtents::provider_backed(Arc::new(MalformedExtentProvider {
            count: TableIndex::new(2),
            range: Err(AxisGeometryError::LineageMismatch),
        }))
        .unwrap();
        assert_eq!(
            axis.snapshot()
                .relative_offset(AxisPosition::START, TableIndex::new(2)),
            Err(AxisGeometryError::LineageMismatch)
        );
    }

    #[test]
    fn provider_backed_measurements_are_sparse_and_publish_with_parent_cas() {
        let axis = AxisExtents::provider_backed(Arc::new(SliceExtentProvider(
            vec![10.0, 20.0, 30.0].into(),
        )))
        .unwrap();
        let base = axis.snapshot();
        let anchor = AxisPosition::new(TableIndex::new(2), 3.0).unwrap();
        let first = base
            .applying_measurements(
                anchor,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 15.0,
                }],
            )
            .unwrap();
        let sibling = base
            .applying_measurements(
                anchor,
                &[AxisMeasurement {
                    index: TableIndex::new(1),
                    extent: 25.0,
                }],
            )
            .unwrap();

        assert_eq!(base.extent_at(TableIndex::ZERO).unwrap(), 10.0);
        // Provider extents are exact by contract, while sparse measurements
        // still record layout corrections without densifying the axis.
        assert!(base.is_measured(TableIndex::ZERO));
        assert_eq!(first.extents.extent_at(TableIndex::ZERO).unwrap(), 15.0);
        assert!(first.extents.is_measured(TableIndex::ZERO));
        assert_eq!(first.anchor_prefix_delta, 5.0);
        assert_eq!(first.extents.measured_count(), 1);

        axis.publish(first.extents).unwrap();
        assert_eq!(axis.snapshot().extent_at(TableIndex::ZERO).unwrap(), 15.0);
        assert_eq!(
            axis.publish(sibling.extents),
            Err(AxisGeometryError::StaleSnapshot)
        );
    }

    #[test]
    fn provider_backed_diagnostics_report_bounded_provider_and_sparse_work() {
        let provider = Arc::new(ConstantExtentProvider::new(TableIndex::new(u64::MAX), 1.0));
        let axis = AxisExtents::provider_backed(provider.clone()).unwrap();
        let range = AxisRange::from_u64(u64::MAX - 2, u64::MAX).unwrap();
        let base = axis.snapshot();

        assert_eq!(base.metric_nodes_visited_for_range(range), 4);
        assert_eq!(provider.range_queries.load(Ordering::Relaxed), 0);

        let measured = base
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::new(u64::MAX - 2),
                    extent: 2.0,
                }],
            )
            .unwrap()
            .extents;
        let work = measured.metric_nodes_visited_for_range(range);
        assert!((4..32).contains(&work), "unexpected metric work: {work}");
        assert!(measured.sparse_node_count() < 32);
    }

    #[test]
    fn estimated_axis_allocates_independently_of_logical_count() {
        let small = AxisExtents::estimated(TableIndex::new(1_000), 24.0).unwrap();
        let huge = AxisExtents::estimated(TableIndex::new(1_000_000_000), 24.0).unwrap();
        assert_eq!(small.snapshot().sparse_node_count(), 1);
        assert_eq!(huge.snapshot().sparse_node_count(), 1);
    }

    #[test]
    fn deep_anchor_roundtrips_without_global_float_placement() {
        let axis = AxisExtents::uniform(TableIndex::new(1_000_000_000), 24.0).unwrap();
        let position = AxisPosition::new(TableIndex::new(900_000_000), 7.25).unwrap();
        let moved = axis.snapshot().advance(position, 100.5).unwrap();
        assert_eq!(moved.leading(), TableIndex::new(900_000_004));
        assert!((moved.intra_cell() - 11.75).abs() < 1e-9);
        assert!(
            (axis
                .snapshot()
                .relative_offset(position, moved.leading())
                .unwrap()
                - 88.75)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn near_u64_max_advance_preserves_subcell_delta() {
        let axis = AxisExtents::uniform(TableIndex::new(u64::MAX), 0.5).unwrap();
        let start = AxisPosition::new(TableIndex::new(u64::MAX - 10), 0.125).unwrap();
        let subcell = axis.snapshot().advance(start, 0.25).unwrap();
        assert_eq!(subcell.leading(), start.leading());
        assert!((subcell.intra_cell() - 0.375).abs() < 1e-12);
        let few_cells = axis.snapshot().advance(start, 2.0).unwrap();
        assert_eq!(few_cells.leading(), TableIndex::new(u64::MAX - 6));
        assert!((few_cells.intra_cell() - 0.125).abs() < 1e-12);
        let backwards = axis.snapshot().advance(start, -2.0).unwrap();
        assert_eq!(backwards.leading(), TableIndex::new(u64::MAX - 14));
        assert!((backwards.intra_cell() - 0.125).abs() < 1e-12);
    }

    #[test]
    fn sparse_measurements_path_copy_and_correct_anchor() {
        let axis = AxisExtents::estimated(TableIndex::new(1_000_000), 20.0).unwrap();
        let old = axis.snapshot();
        let anchor = AxisPosition::new(TableIndex::new(500_000), 4.0).unwrap();
        let update = old
            .applying_measurements(
                anchor,
                &[AxisMeasurement {
                    index: TableIndex::new(10),
                    extent: 40.0,
                }],
            )
            .unwrap();
        assert_eq!(old.extent_at(TableIndex::new(10)).unwrap(), 20.0);
        assert_eq!(update.extents.extent_at(TableIndex::new(10)).unwrap(), 40.0);
        assert_eq!(update.corrected_anchor.leading(), anchor.leading());
        assert!((update.corrected_anchor.intra_cell() - anchor.intra_cell()).abs() < 1e-9);
        assert_eq!(update.anchor_prefix_delta, 20.0);
    }

    #[test]
    fn source_blocks_use_partial_and_middle_prefix_summaries() {
        let blocks: Arc<[AxisExtentBlock]> = vec![
            AxisExtentBlock {
                start: TableIndex::new(2),
                extents: vec![20.0, 30.0, 40.0].into(),
            },
            AxisExtentBlock {
                start: TableIndex::new(10),
                extents: vec![5.0, 15.0].into(),
            },
            AxisExtentBlock {
                start: TableIndex::new(20),
                extents: vec![100.0, 200.0].into(),
            },
        ]
        .into();
        let axis = AxisExtents::source_backed(TableIndex::new(30), 10.0, blocks).unwrap();
        let snapshot = axis.snapshot();
        let anchor = AxisPosition::new(TableIndex::new(3), 0.0).unwrap();
        assert_eq!(
            snapshot
                .relative_offset(anchor, TableIndex::new(21))
                .unwrap(),
            320.0
        );
        assert_eq!(snapshot.extent_at(TableIndex::new(9)).unwrap(), 10.0);
        assert!(!snapshot.is_measured(TableIndex::new(9)));
        assert!(snapshot.is_measured(TableIndex::new(10)));
    }

    #[test]
    fn source_blocks_reject_invalid_layouts() {
        let overlapping: Arc<[AxisExtentBlock]> = vec![
            AxisExtentBlock {
                start: TableIndex::new(1),
                extents: vec![10.0, 10.0].into(),
            },
            AxisExtentBlock {
                start: TableIndex::new(2),
                extents: vec![10.0].into(),
            },
        ]
        .into();
        assert!(matches!(
            AxisExtents::source_backed(TableIndex::new(5), 10.0, overlapping),
            Err(AxisGeometryError::OverlappingExtentBlocks)
        ));
        let out_of_range: Arc<[AxisExtentBlock]> = vec![AxisExtentBlock {
            start: TableIndex::new(4),
            extents: vec![10.0, 10.0].into(),
        }]
        .into();
        assert!(matches!(
            AxisExtents::source_backed(TableIndex::new(5), 10.0, out_of_range),
            Err(AxisGeometryError::InvalidExtentBlock)
        ));
    }

    #[test]
    fn publication_rejects_sibling_and_detached_branches() {
        let axis = AxisExtents::estimated(TableIndex::new(10), 10.0).unwrap();
        let base = axis.snapshot();
        let first = base
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::new(1),
                    extent: 11.0,
                }],
            )
            .unwrap();
        let sibling = base
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::new(2),
                    extent: 12.0,
                }],
            )
            .unwrap();
        axis.publish(first.extents).unwrap();
        assert_eq!(
            axis.publish(sibling.extents),
            Err(AxisGeometryError::StaleSnapshot)
        );

        let axis = AxisExtents::estimated(TableIndex::new(10), 10.0).unwrap();
        let base = axis.snapshot();
        let detached_one = base
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::new(3),
                    extent: 13.0,
                }],
            )
            .unwrap();
        let detached_two = detached_one
            .extents
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::new(4),
                    extent: 14.0,
                }],
            )
            .unwrap();
        let competitor = base
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::new(5),
                    extent: 15.0,
                }],
            )
            .unwrap();
        axis.publish(competitor.extents).unwrap();
        assert_eq!(
            axis.publish(detached_two.extents),
            Err(AxisGeometryError::StaleSnapshot)
        );
    }

    #[test]
    fn publication_rejects_foreign_lineage() {
        let first = AxisExtents::estimated(TableIndex::new(3), 10.0).unwrap();
        let second = AxisExtents::estimated(TableIndex::new(3), 10.0).unwrap();
        assert_eq!(
            first.publish(second.snapshot()),
            Err(AxisGeometryError::LineageMismatch)
        );
        let update = second
            .snapshot()
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::new(0),
                    extent: 12.0,
                }],
            )
            .unwrap();
        assert_eq!(
            first.publish(update.extents),
            Err(AxisGeometryError::LineageMismatch)
        );
    }

    #[test]
    fn fraction_one_aligns_trailing_edge_near_u64_max() {
        let axis = AxisExtents::uniform(TableIndex::new(u64::MAX), 0.5).unwrap();
        let position = axis
            .snapshot()
            .position_at_scroll_fraction(1.0, 2.0)
            .unwrap();
        assert_eq!(position.leading(), TableIndex::new(u64::MAX - 4));
        assert_eq!(position.intra_cell(), 0.0);
    }

    #[test]
    fn small_axis_roundtrips_all_storage_modes() {
        let declared: Arc<[AxisExtentBlock]> = vec![AxisExtentBlock {
            start: TableIndex::ZERO,
            extents: vec![10.0, 20.0, 30.0, 40.0].into(),
        }]
        .into();
        let axes = [
            AxisExtents::uniform(TableIndex::new(4), 20.0).unwrap(),
            AxisExtents::estimated(TableIndex::new(4), 20.0).unwrap(),
            AxisExtents::source_backed(TableIndex::new(4), 1.0, declared).unwrap(),
            AxisExtents::provider_backed(Arc::new(SliceExtentProvider(
                vec![10.0, 20.0, 30.0, 40.0].into(),
            )))
            .unwrap(),
        ];
        for axis in axes {
            let snapshot = axis.snapshot();
            for index in 0..4 {
                let target = TableIndex::new(index);
                let offset = snapshot
                    .relative_offset(AxisPosition::START, target)
                    .unwrap();
                let position = snapshot.advance(AxisPosition::START, offset).unwrap();
                assert_eq!(position, AxisPosition::new(target, 0.0).unwrap());
            }
        }
    }

    #[test]
    fn non_roundtrippable_measurement_correction_is_rejected() {
        let axis = AxisExtents::estimated(TableIndex::new(1), 1e300).unwrap();
        assert!(matches!(
            axis.snapshot().applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 1.0,
                }],
            ),
            Err(AxisGeometryError::UnrepresentableDistance)
        ));
    }

    #[test]
    fn repeated_measurement_replaces_entry_without_growing_count() {
        let axis = AxisExtents::estimated(TableIndex::new(2), 10.0).unwrap();
        let first = axis
            .snapshot()
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 12.0,
                }],
            )
            .unwrap();
        let second = first
            .extents
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 14.0,
                }],
            )
            .unwrap();
        assert_eq!(second.extents.measured_count(), 1);
        assert_eq!(second.extents.extent_at(TableIndex::ZERO).unwrap(), 14.0);
    }

    #[test]
    fn estimated_axis_randomized_ranges_match_dense_oracle() {
        let count = 128_usize;
        let axis = AxisExtents::estimated(TableIndex::new(count as u64), 10.0).unwrap();
        let mut snapshot = axis.snapshot();
        let mut dense = vec![10.0; count];
        let mut random = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..512 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let index = (random as usize) % count;
            let extent = (random % 500 + 1) as f64 / 10.0;
            dense[index] = extent;
            snapshot = snapshot
                .applying_measurements(
                    AxisPosition::START,
                    &[AxisMeasurement {
                        index: TableIndex::new(index as u64),
                        extent,
                    }],
                )
                .unwrap()
                .extents;
        }

        for anchor_index in (0..count).step_by(11) {
            let intra = dense[anchor_index] / 3.0;
            let anchor = AxisPosition::new(TableIndex::new(anchor_index as u64), intra).unwrap();
            for target in (0..=count).step_by(7) {
                let expected = if target >= anchor_index {
                    dense[anchor_index..target].iter().sum::<f64>() - intra
                } else {
                    -dense[target..anchor_index].iter().sum::<f64>() - intra
                };
                let actual = snapshot
                    .relative_offset(anchor, TableIndex::new(target as u64))
                    .unwrap();
                assert!((actual - expected).abs() < 1e-9);
                let moved = snapshot.advance(anchor, actual).unwrap();
                assert_eq!(moved.leading(), TableIndex::new(target as u64));
                assert!(moved.intra_cell().abs() < 1e-9);
            }
        }
    }
}
