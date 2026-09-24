use smallvec::SmallVec;

use super::logical::{CellRange, TableIndex};

/// Bounded description of logical cell ranges whose source content changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GridChangeSet {
    reset: bool,
    ranges: SmallVec<[CellRange; 4]>,
}

impl GridChangeSet {
    #[must_use]
    pub fn none() -> Self {
        Self {
            reset: false,
            ranges: SmallVec::new(),
        }
    }

    #[must_use]
    pub fn reset() -> Self {
        Self {
            reset: true,
            ranges: SmallVec::new(),
        }
    }

    #[must_use]
    pub fn from_range(range: CellRange) -> Self {
        Self {
            reset: false,
            ranges: smallvec::smallvec![range],
        }
    }

    #[must_use]
    pub const fn is_reset(&self) -> bool {
        self.reset
    }

    /// Bounded changed rectangles carried by this update.
    ///
    /// Compound virtualizers use this slice to project global semantic
    /// coordinates into their constant number of local segments. The slice is
    /// empty for a reset and never grows beyond the caller's coalescing budget.
    #[must_use]
    pub fn ranges(&self) -> &[CellRange] {
        &self.ranges
    }

    #[must_use]
    pub fn intersects(&self, row: TableIndex, column: TableIndex) -> bool {
        self.reset
            || self
                .ranges
                .iter()
                .any(|range| range.rows.contains(row) && range.columns.contains(column))
    }

    pub fn coalesce(&mut self, other: &Self, max_ranges: usize) {
        if self.reset || other.reset {
            *self = Self::reset();
            return;
        }
        for range in &other.ranges {
            if !self.ranges.contains(range) {
                self.ranges.push(*range);
            }
            if self.ranges.len() > max_ranges {
                *self = Self::reset();
                return;
            }
        }
    }
}

impl Default for GridChangeSet {
    fn default() -> Self {
        Self::none()
    }
}

/// Monotonic source revision paired with the bounded ranges changed at it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GridContentUpdate {
    pub revision: u64,
    pub changes: GridChangeSet,
}

impl GridContentUpdate {
    #[must_use]
    pub fn initial() -> Self {
        Self {
            revision: 0,
            changes: GridChangeSet::reset(),
        }
    }

    #[must_use]
    pub const fn new(revision: u64, changes: GridChangeSet) -> Self {
        Self { revision, changes }
    }
}

impl Default for GridContentUpdate {
    fn default() -> Self {
        Self::initial()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composites::virtual_grid::AxisRange;

    fn range(row: u64, column: u64) -> CellRange {
        CellRange::new(
            AxisRange::from_u64(row, row + 1).unwrap(),
            AxisRange::from_u64(column, column + 1).unwrap(),
        )
    }

    #[test]
    fn change_set_intersects_only_declared_cells() {
        let changes = GridChangeSet::from_range(range(7, 9));
        assert!(changes.intersects(TableIndex::new(7), TableIndex::new(9)));
        assert!(!changes.intersects(TableIndex::new(8), TableIndex::new(9)));
    }

    #[test]
    fn coalesce_escalates_to_reset_when_bounded_capacity_is_exceeded() {
        let mut changes = GridChangeSet::from_range(range(1, 1));
        changes.coalesce(&GridChangeSet::from_range(range(2, 2)), 1);
        assert!(changes.is_reset());
    }
}
