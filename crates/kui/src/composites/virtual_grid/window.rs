//! Exact half-open visible, overscan, and predicted windows.

use std::num::NonZeroUsize;

use super::extent::AxisExtentSnapshot;
use super::logical::{AxisGeometryError, AxisPosition, AxisRange, CellRange, TableIndex};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisWindowRequest {
    pub position: AxisPosition,
    pub viewport_extent: f64,
    pub overscan_before: f64,
    pub overscan_after: f64,
    pub predicted_before: f64,
    pub predicted_after: f64,
}

/// Extra pixel reach beyond an axis' overscan window.
///
/// The two sides are independent so compound virtualizers can bias bounded
/// speculative work exclusively toward the current direction of travel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AxisWindowPrediction {
    pub before: f64,
    pub after: f64,
}

/// Per-axis predictive reach for one prepared grid viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GridWindowPrediction {
    pub rows: AxisWindowPrediction,
    pub columns: AxisWindowPrediction,
}

/// Default maximum amount of bounded realization/projection work authorized
/// for one virtualized frame.
pub const DEFAULT_REALIZATION_BUDGET: usize = 16_384;

/// Per-frame resource authorization for bounded virtualized work.
///
/// This is never a logical row or column ceiling. Deep windows remain legal
/// when their exact bounded cardinality fits this budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RealizationBudget {
    max_frame_items: NonZeroUsize,
}

impl RealizationBudget {
    /// Construct a frame budget whose non-zero invariant is represented by
    /// the argument type.
    pub const fn new(max_frame_items: NonZeroUsize) -> Self {
        Self { max_frame_items }
    }

    /// Checked convenience constructor for dynamically supplied limits.
    pub const fn try_new(max_frame_items: usize) -> Option<Self> {
        match NonZeroUsize::new(max_frame_items) {
            Some(max_frame_items) => Some(Self::new(max_frame_items)),
            None => None,
        }
    }

    #[must_use]
    pub const fn max_frame_items(self) -> usize {
        self.max_frame_items.get()
    }

    /// Authorize one exact Cartesian realization window plus independently
    /// retained pins without narrowing through `usize`.
    pub fn authorize(self, range: CellRange, pinned_items: usize) -> Result<(), AxisGeometryError> {
        self.authorize_items(realization_items(range, pinned_items))
    }

    /// Authorize a compound owner's already checked aggregate item count.
    pub fn authorize_items(self, required: u128) -> Result<(), AxisGeometryError> {
        let limit = self.max_frame_items();
        if required > limit as u128 {
            Err(AxisGeometryError::RealizationBudgetExceeded { required, limit })
        } else {
            Ok(())
        }
    }
}

impl Default for RealizationBudget {
    fn default() -> Self {
        Self::new(
            NonZeroUsize::new(DEFAULT_REALIZATION_BUDGET)
                .expect("the default realization budget is non-zero"),
        )
    }
}

pub(crate) fn realization_items(range: CellRange, pinned_items: usize) -> u128 {
    u128::from(range.rows.len())
        .checked_mul(u128::from(range.columns.len()))
        .and_then(|cells| cells.checked_add(pinned_items as u128))
        .unwrap_or(u128::MAX)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AxisWindow {
    pub visible: AxisRange,
    pub overscan: AxisRange,
    pub predicted: AxisRange,
    pub(crate) lineage: u64,
    pub(crate) version: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GridWindow {
    pub visible: CellRange,
    pub overscan: CellRange,
    pub predicted: CellRange,
    pub(crate) row_lineage: u64,
    pub(crate) row_version: u64,
    pub(crate) column_lineage: u64,
    pub(crate) column_version: u64,
}

pub fn calculate_axis_window(
    extents: &AxisExtentSnapshot,
    request: AxisWindowRequest,
) -> Result<AxisWindow, AxisGeometryError> {
    validate_request(request)?;
    let empty = AxisRange::new(TableIndex::ZERO, TableIndex::ZERO)?;
    if extents.count() == TableIndex::ZERO || request.viewport_extent == 0.0 {
        return Ok(AxisWindow {
            visible: empty,
            overscan: empty,
            predicted: empty,
            lineage: extents.lineage(),
            version: extents.version(),
        });
    }

    let visible_start = extents.normalize(request.position)?;
    let visible_end = extents.advance(visible_start, request.viewport_extent)?;
    let overscan_start = extents.advance(visible_start, -request.overscan_before)?;
    let overscan_end = extents.advance(visible_end, request.overscan_after)?;
    let predicted_start = extents.advance(overscan_start, -request.predicted_before)?;
    let predicted_end = extents.advance(overscan_end, request.predicted_after)?;

    Ok(AxisWindow {
        visible: AxisRange::new(
            visible_start.leading(),
            end_exclusive(extents, visible_end)?,
        )?,
        overscan: AxisRange::new(
            overscan_start.leading(),
            end_exclusive(extents, overscan_end)?,
        )?,
        predicted: AxisRange::new(
            predicted_start.leading(),
            end_exclusive(extents, predicted_end)?,
        )?,
        lineage: extents.lineage(),
        version: extents.version(),
    })
}

pub fn calculate_grid_window(
    rows: &AxisExtentSnapshot,
    columns: &AxisExtentSnapshot,
    row_request: AxisWindowRequest,
    column_request: AxisWindowRequest,
) -> Result<GridWindow, AxisGeometryError> {
    let row_window = calculate_axis_window(rows, row_request)?;
    let column_window = calculate_axis_window(columns, column_request)?;
    Ok(GridWindow {
        visible: CellRange::new(row_window.visible, column_window.visible),
        overscan: CellRange::new(row_window.overscan, column_window.overscan),
        predicted: CellRange::new(row_window.predicted, column_window.predicted),
        row_lineage: rows.lineage(),
        row_version: rows.version(),
        column_lineage: columns.lineage(),
        column_version: columns.version(),
    })
}

fn end_exclusive(
    extents: &AxisExtentSnapshot,
    position: AxisPosition,
) -> Result<TableIndex, AxisGeometryError> {
    if position.leading() == extents.count() || position.intra_cell() == 0.0 {
        Ok(position.leading())
    } else {
        position.leading().checked_add(1)
    }
}

fn validate_request(request: AxisWindowRequest) -> Result<(), AxisGeometryError> {
    for extent in [
        request.viewport_extent,
        request.overscan_before,
        request.overscan_after,
        request.predicted_before,
        request.predicted_after,
    ] {
        if !extent.is_finite() {
            return Err(AxisGeometryError::NonFiniteExtent);
        }
        if extent < 0.0 {
            return Err(AxisGeometryError::NegativeExtent);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composites::virtual_grid::AxisExtents;

    fn request(position: AxisPosition, viewport_extent: f64) -> AxisWindowRequest {
        AxisWindowRequest {
            position,
            viewport_extent,
            overscan_before: 0.0,
            overscan_after: 0.0,
            predicted_before: 0.0,
            predicted_after: 0.0,
        }
    }

    #[test]
    fn deep_axis_window_is_half_open_and_viewport_bounded() {
        let extents = AxisExtents::uniform(TableIndex::new(1_000_000_000), 25.0).unwrap();
        let window = calculate_axis_window(
            &extents.snapshot(),
            AxisWindowRequest {
                position: AxisPosition::new(TableIndex::new(900_000_000), 10.0).unwrap(),
                viewport_extent: 100.0,
                overscan_before: 50.0,
                overscan_after: 50.0,
                predicted_before: 0.0,
                predicted_after: 200.0,
            },
        )
        .unwrap();
        assert_eq!(
            window.visible,
            AxisRange::from_u64(900_000_000, 900_000_005).unwrap()
        );
        assert_eq!(
            window.overscan,
            AxisRange::from_u64(899_999_998, 900_000_007).unwrap()
        );
        assert_eq!(
            window.predicted,
            AxisRange::from_u64(899_999_998, 900_000_015).unwrap()
        );
    }

    #[test]
    fn exact_boundary_excludes_next_cell_but_partial_cell_includes_it() {
        let extents = AxisExtents::uniform(TableIndex::new(10), 10.0).unwrap();
        let exact =
            calculate_axis_window(&extents.snapshot(), request(AxisPosition::START, 10.0)).unwrap();
        assert_eq!(exact.visible, AxisRange::from_u64(0, 1).unwrap());

        let partial = calculate_axis_window(
            &extents.snapshot(),
            request(AxisPosition::START, 10.0 + f64::EPSILON * 16.0),
        )
        .unwrap();
        assert_eq!(partial.visible, AxisRange::from_u64(0, 2).unwrap());
    }

    #[test]
    fn zero_count_or_viewport_returns_empty_origin_windows() {
        let empty_axis = AxisExtents::uniform(TableIndex::ZERO, 10.0).unwrap();
        let empty =
            calculate_axis_window(&empty_axis.snapshot(), request(AxisPosition::START, 100.0))
                .unwrap();
        let origin = AxisRange::from_u64(0, 0).unwrap();
        assert_eq!(empty.visible, origin);
        assert_eq!(empty.overscan, origin);
        assert_eq!(empty.predicted, origin);

        let axis = AxisExtents::uniform(TableIndex::new(100), 10.0).unwrap();
        let zero = calculate_axis_window(
            &axis.snapshot(),
            request(AxisPosition::new(TableIndex::new(50), 5.0).unwrap(), 0.0),
        )
        .unwrap();
        assert_eq!(zero.visible, origin);
    }

    #[test]
    fn near_max_window_never_increments_the_end_sentinel() {
        let extents = AxisExtents::uniform(TableIndex::new(u64::MAX), 0.5).unwrap();
        let window = calculate_axis_window(
            &extents.snapshot(),
            request(
                AxisPosition::new(TableIndex::new(u64::MAX - 3), 0.25).unwrap(),
                2.0,
            ),
        )
        .unwrap();
        assert_eq!(
            window.visible,
            AxisRange::from_u64(u64::MAX - 3, u64::MAX).unwrap()
        );
    }

    #[test]
    fn grid_window_combines_the_exact_axis_tiers() {
        let rows = AxisExtents::uniform(TableIndex::new(5), 20.0).unwrap();
        let columns = AxisExtents::uniform(TableIndex::new(5), 50.0).unwrap();
        let grid = calculate_grid_window(
            &rows.snapshot(),
            &columns.snapshot(),
            request(AxisPosition::START, 21.0),
            request(AxisPosition::START, 51.0),
        )
        .unwrap();
        assert_eq!(grid.visible.rows, AxisRange::from_u64(0, 2).unwrap());
        assert_eq!(grid.visible.columns, AxisRange::from_u64(0, 2).unwrap());
    }

    #[test]
    fn realization_budget_accepts_the_exact_limit_and_rejects_one_more() {
        let budget = RealizationBudget::try_new(4).unwrap();
        let exact = CellRange::new(
            AxisRange::from_u64(10, 12).unwrap(),
            AxisRange::from_u64(20, 22).unwrap(),
        );
        assert_eq!(budget.authorize(exact, 0), Ok(()));
        assert_eq!(
            budget.authorize(exact, 1),
            Err(AxisGeometryError::RealizationBudgetExceeded {
                required: 5,
                limit: 4,
            }),
        );
    }

    #[test]
    fn realization_budget_uses_checked_u128_and_not_deep_logical_indexes() {
        let budget = RealizationBudget::try_new(16).unwrap();
        let deep = CellRange::new(
            AxisRange::from_u64(u64::MAX - 3, u64::MAX).unwrap(),
            AxisRange::from_u64(u64::MAX - 4, u64::MAX).unwrap(),
        );
        assert_eq!(budget.authorize(deep, 4), Ok(()));

        let enormous = CellRange::new(
            AxisRange::from_u64(0, u64::MAX).unwrap(),
            AxisRange::from_u64(0, u64::MAX).unwrap(),
        );
        assert_eq!(
            budget.authorize(enormous, 0),
            Err(AxisGeometryError::RealizationBudgetExceeded {
                required: u128::from(u64::MAX) * u128::from(u64::MAX),
                limit: 16,
            }),
        );
    }
}
