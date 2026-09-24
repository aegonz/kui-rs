//! Checked global/segment coordinate and sparse metric projections.

use std::fmt;
use std::sync::Arc;

use kui::composites::{
    AxisExtentProvider, AxisExtentSnapshot, AxisExtents, AxisGeometryError, AxisPosition,
    AxisRange, TableIndex,
};

use crate::source::{ColumnLayoutSnapshot, ColumnRevisions, TableKey};

/// One contiguous column segment expressed in global Table coordinates.
///
/// Frozen and scrolling children use local coordinates internally, but every
/// source, action, demand, selection, and public position remains global.
/// Keeping this conversion in one checked value prevents ad-hoc additions at
/// the frozen boundary and remains valid all the way to `u64::MAX`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ColumnSegmentMap {
    global: AxisRange,
}

impl ColumnSegmentMap {
    pub(crate) const fn new(global: AxisRange) -> Self {
        Self { global }
    }

    pub(crate) fn count(self) -> TableIndex {
        TableIndex::new(self.global.len())
    }

    pub(crate) const fn global(self) -> AxisRange {
        self.global
    }

    pub(crate) fn to_global(self, local: TableIndex) -> Result<TableIndex, AxisGeometryError> {
        if local >= self.count() {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        self.global.start().checked_add(local.get())
    }

    pub(crate) fn to_local(self, global: TableIndex) -> Option<TableIndex> {
        self.global
            .contains(global)
            .then(|| TableIndex::new(global.get() - self.global.start().get()))
    }

    pub(crate) fn range_to_global(self, local: AxisRange) -> Result<AxisRange, AxisGeometryError> {
        if local.end_exclusive() > self.count() {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        AxisRange::new(
            self.global.start().checked_add(local.start().get())?,
            self.global
                .start()
                .checked_add(local.end_exclusive().get())?,
        )
    }

    pub(crate) fn position_to_global(
        self,
        local: AxisPosition,
    ) -> Result<AxisPosition, AxisGeometryError> {
        if local.leading() > self.count()
            || (local.leading() == self.count() && local.intra_cell() != 0.0)
        {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        AxisPosition::new(
            self.global.start().checked_add(local.leading().get())?,
            local.intra_cell(),
        )
    }

    pub(crate) fn position_to_local(
        self,
        global: AxisPosition,
    ) -> Result<AxisPosition, AxisGeometryError> {
        let leading = global.leading();
        if leading < self.global.start()
            || leading > self.global.end_exclusive()
            || (leading == self.global.end_exclusive() && global.intra_cell() != 0.0)
        {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        AxisPosition::new(
            TableIndex::new(leading.get() - self.global.start().get()),
            global.intra_cell(),
        )
    }
}

/// Sparse axis provider over one immutable global column-layout snapshot.
#[derive(Clone)]
pub(crate) struct ColumnMetricView {
    metrics: AxisExtentSnapshot,
    segment: ColumnSegmentMap,
}

impl ColumnMetricView {
    pub(crate) const fn new(metrics: AxisExtentSnapshot, segment: ColumnSegmentMap) -> Self {
        Self { metrics, segment }
    }

    pub(crate) fn into_axis(self) -> Result<AxisExtents, AxisGeometryError> {
        if let Some(size) = self.metrics.uniform_extent() {
            return AxisExtents::uniform(self.segment.count(), size);
        }
        AxisExtents::provider_backed(Arc::new(self))
    }
}

impl fmt::Debug for ColumnMetricView {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ColumnMetricView")
            .field("segment", &self.segment)
            .field("metrics", &self.metrics)
            .finish()
    }
}

impl AxisExtentProvider for ColumnMetricView {
    fn count(&self) -> TableIndex {
        self.segment.count()
    }

    fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
        self.metrics
            .extent_for_range(self.segment.range_to_global(range)?)
    }

    fn advance_position(
        &self,
        position: AxisPosition,
        delta: f64,
    ) -> Option<Result<AxisPosition, AxisGeometryError>> {
        let global = match self.segment.position_to_global(position) {
            Ok(global) => global,
            Err(error) => return Some(Err(error)),
        };
        self.metrics
            .try_advance_direct(global, delta)
            .map(|result| {
                result.and_then(|global| {
                    if global.leading() < self.segment.global().start() {
                        return Ok(AxisPosition::START);
                    }
                    if global.leading() >= self.segment.global().end_exclusive() {
                        return AxisPosition::new(self.segment.count(), 0.0);
                    }
                    self.segment.position_to_local(global)
                })
            })
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn metric_nodes_visited(&self, range: AxisRange) -> usize {
        let Ok(global) = self.segment.range_to_global(range) else {
            return 0;
        };
        self.metrics
            .metric_nodes_visited_for_range(global)
            .saturating_add(1)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ResizePreviewGeometryKey<ColumnKey> {
    pub(crate) column: ColumnKey,
    pub(crate) observed_index: TableIndex,
    pub(crate) width_bits: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ColumnSegmentAxesKey<ColumnKey> {
    route_epoch: u64,
    schema: u64,
    order: u64,
    metrics: u64,
    constraint_width_bits: u64,
    split: TableIndex,
    preview: Option<ResizePreviewGeometryKey<ColumnKey>>,
}

#[derive(Clone)]
pub(crate) struct ColumnSegmentAxes {
    pub(crate) frozen_map: ColumnSegmentMap,
    pub(crate) scrolling_map: ColumnSegmentMap,
    pub(crate) frozen: AxisExtents,
    pub(crate) scrolling: AxisExtents,
}

struct CachedColumnSegmentAxes<ColumnKey> {
    key: ColumnSegmentAxesKey<ColumnKey>,
    metrics: AxisExtentSnapshot,
    axes: ColumnSegmentAxes,
}

pub(crate) struct ColumnSegmentAxesCache<ColumnKey> {
    current: Option<CachedColumnSegmentAxes<ColumnKey>>,
}

impl<ColumnKey> Default for ColumnSegmentAxesCache<ColumnKey> {
    fn default() -> Self {
        Self { current: None }
    }
}

impl<ColumnKey: TableKey> ColumnSegmentAxesCache<ColumnKey> {
    pub(crate) fn clear(&mut self) {
        self.current = None;
    }

    pub(crate) fn resolve(
        &mut self,
        route_epoch: u64,
        layout: &ColumnLayoutSnapshot,
        split: TableIndex,
        preview: Option<ResizePreviewGeometryKey<ColumnKey>>,
    ) -> Result<&ColumnSegmentAxes, AxisGeometryError> {
        let count = layout.metrics.count();
        let split = split.min(count);
        let ColumnRevisions {
            schema,
            order,
            metrics,
            ..
        } = layout.revisions;
        let key = ColumnSegmentAxesKey {
            route_epoch,
            schema,
            order,
            metrics,
            constraint_width_bits: layout.constraint_width.to_bits(),
            split,
            preview,
        };
        let reusable = self
            .current
            .as_ref()
            .is_some_and(|cached| cached.key == key && cached.metrics.same_state(&layout.metrics));
        if !reusable {
            let frozen_map = ColumnSegmentMap::new(AxisRange::new(TableIndex::ZERO, split)?);
            let scrolling_map = ColumnSegmentMap::new(AxisRange::new(split, count)?);
            let frozen = ColumnMetricView::new(layout.metrics.clone(), frozen_map).into_axis()?;
            let scrolling =
                ColumnMetricView::new(layout.metrics.clone(), scrolling_map).into_axis()?;
            self.current = Some(CachedColumnSegmentAxes {
                key,
                metrics: layout.metrics.clone(),
                axes: ColumnSegmentAxes {
                    frozen_map,
                    scrolling_map,
                    frozen,
                    scrolling,
                },
            });
        }
        Ok(&self.current.as_ref().expect("cache was populated").axes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui::composites::AxisExtentBlock;

    fn nonuniform_segment_axis(range: AxisRange) -> AxisExtentSnapshot {
        let global = AxisExtents::source_backed(
            TableIndex::new(8),
            10.0,
            Arc::from([AxisExtentBlock {
                start: TableIndex::new(1),
                extents: Arc::from([13.0, 21.0, 7.0, 18.0]),
            }]),
        )
        .expect("nonuniform global axis is valid");
        ColumnMetricView::new(global.snapshot(), ColumnSegmentMap::new(range))
            .into_axis()
            .expect("nonuniform segment axis is valid")
            .snapshot()
    }

    #[test]
    fn checked_segment_mapping_supports_end_anchors_and_near_max_ranges() {
        let map = ColumnSegmentMap::new(
            AxisRange::from_u64(u64::MAX - 4, u64::MAX).expect("near-max segment is valid"),
        );
        assert_eq!(map.count(), TableIndex::new(4));
        assert_eq!(
            map.to_global(TableIndex::new(3)).unwrap(),
            TableIndex::new(u64::MAX - 1)
        );
        assert_eq!(
            map.to_global(TableIndex::new(4)),
            Err(AxisGeometryError::IndexOutOfBounds)
        );
        assert_eq!(
            map.to_local(TableIndex::new(u64::MAX - 2)),
            Some(TableIndex::new(2))
        );
        let local_end = AxisPosition::new(TableIndex::new(4), 0.0).unwrap();
        assert_eq!(
            map.position_to_global(local_end).unwrap(),
            AxisPosition::new(TableIndex::new(u64::MAX), 0.0).unwrap()
        );
        assert_eq!(
            map.position_to_local(map.position_to_global(local_end).unwrap()),
            Ok(local_end)
        );
        let invalid_end = AxisPosition::new(TableIndex::new(4), 0.5).unwrap();
        assert_eq!(
            map.position_to_global(invalid_end),
            Err(AxisGeometryError::IndexOutOfBounds)
        );
        let invalid_global_end = AxisPosition::new(TableIndex::new(u64::MAX), 0.5).unwrap();
        assert_eq!(
            map.position_to_local(invalid_global_end),
            Err(AxisGeometryError::IndexOutOfBounds)
        );
        assert_eq!(
            map.position_to_local(AxisPosition::START),
            Err(AxisGeometryError::IndexOutOfBounds)
        );

        let ordinary = ColumnSegmentMap::new(AxisRange::from_u64(4, 8).unwrap());
        assert_eq!(
            ordinary.position_to_local(AxisPosition::new(TableIndex::new(9), 0.0).unwrap()),
            Err(AxisGeometryError::IndexOutOfBounds)
        );

        let empty = ColumnSegmentMap::new(AxisRange::from_u64(7, 7).unwrap());
        let empty_anchor = AxisPosition::new(TableIndex::new(7), 0.0).unwrap();
        assert_eq!(
            empty.position_to_local(empty_anchor),
            Ok(AxisPosition::START)
        );
        assert_eq!(
            empty.position_to_local(AxisPosition::new(TableIndex::new(7), 0.25).unwrap()),
            Err(AxisGeometryError::IndexOutOfBounds)
        );
    }

    #[test]
    fn segment_metric_view_maps_once_without_materializing_prefixes() {
        let global = AxisExtents::estimated(TableIndex::new(1_000_000_000), 80.0)
            .expect("global axis is valid");
        let map = ColumnSegmentMap::new(AxisRange::from_u64(900_000_000, 1_000_000_000).unwrap());
        let axis = ColumnMetricView::new(global.snapshot(), map)
            .into_axis()
            .expect("segment axis is valid");
        let snapshot = axis.snapshot();
        assert_eq!(snapshot.count(), TableIndex::new(100_000_000));
        assert_eq!(
            snapshot
                .extent_for_range(AxisRange::from_u64(50, 55).unwrap())
                .unwrap(),
            400.0
        );
        assert!(
            snapshot.metric_nodes_visited_for_range(AxisRange::from_u64(0, 100_000_000).unwrap())
                < 32,
            "diagnostic work follows the sparse source query, not segment length"
        );
    }

    #[test]
    fn nonuniform_frozen_segment_direct_inverse_preserves_intra_cell_at_its_start() {
        let snapshot = nonuniform_segment_axis(AxisRange::from_u64(0, 3).unwrap());
        let delta = -(snapshot.extent_at(TableIndex::ZERO).unwrap() - 4.25);

        assert_eq!(
            snapshot
                .advance(AxisPosition::new(TableIndex::new(1), 0.0).unwrap(), delta)
                .unwrap(),
            AxisPosition::new(TableIndex::ZERO, 4.25).unwrap(),
        );
    }

    #[test]
    fn nonuniform_scrolling_segment_direct_inverse_preserves_intra_cell_at_frozen_split() {
        let snapshot = nonuniform_segment_axis(AxisRange::from_u64(3, 8).unwrap());
        let delta = -(snapshot.extent_at(TableIndex::ZERO).unwrap() - 4.25);

        assert_eq!(
            snapshot
                .advance(AxisPosition::new(TableIndex::new(1), 0.0).unwrap(), delta)
                .unwrap(),
            AxisPosition::new(TableIndex::ZERO, 4.25).unwrap(),
        );
    }

    fn layout(metrics: AxisExtentSnapshot, metrics_revision: u64) -> ColumnLayoutSnapshot {
        ColumnLayoutSnapshot {
            revisions: ColumnRevisions {
                metrics: metrics_revision,
                ..ColumnRevisions::default()
            },
            constraint_width: 500.0,
            total_estimate: metrics.estimated_total().unwrap(),
            metrics,
        }
    }

    #[test]
    fn segment_axis_cache_requires_geometry_identity_not_revision_numbers_alone() {
        let first = AxisExtents::uniform(TableIndex::new(10), 80.0).unwrap();
        let sibling = AxisExtents::uniform(TableIndex::new(10), 80.0).unwrap();
        let mut cache = ColumnSegmentAxesCache::<u64>::default();
        let first_layout = layout(first.snapshot(), 7);
        let first_axis = cache
            .resolve(3, &first_layout, TableIndex::new(2), None)
            .unwrap()
            .scrolling
            .snapshot();
        let axes = cache
            .resolve(3, &first_layout, TableIndex::new(2), None)
            .unwrap();
        assert_eq!(axes.frozen.snapshot().count(), TableIndex::new(2));
        assert_eq!(
            axes.frozen_map.to_global(TableIndex::new(1)).unwrap(),
            TableIndex::new(1)
        );
        assert_eq!(
            axes.scrolling_map.to_global(TableIndex::ZERO).unwrap(),
            TableIndex::new(2)
        );
        let reused_axis = cache
            .resolve(3, &first_layout, TableIndex::new(2), None)
            .unwrap()
            .scrolling
            .snapshot();
        assert!(reused_axis.same_state(&first_axis));

        let sibling_layout = layout(sibling.snapshot(), 7);
        let replaced_axis = cache
            .resolve(3, &sibling_layout, TableIndex::new(2), None)
            .unwrap()
            .scrolling
            .snapshot();
        assert!(!replaced_axis.same_state(&first_axis));

        cache.clear();
        let after_clear = cache
            .resolve(3, &sibling_layout, TableIndex::new(2), None)
            .unwrap()
            .scrolling
            .snapshot();
        assert!(!after_clear.same_state(&replaced_axis));
    }
}
