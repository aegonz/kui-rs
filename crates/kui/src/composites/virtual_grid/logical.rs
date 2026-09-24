use core::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AxisGeometryError {
    IndexOverflow,
    IndexUnderflow,
    IndexOutOfBounds,
    InvalidRange,
    InvalidExtentBlock,
    OverlappingExtentBlocks,
    CountMismatch,
    LineageMismatch,
    StaleSnapshot,
    NonFiniteOffset,
    NegativeOffset,
    NonFiniteExtent,
    NegativeExtent,
    ZeroExtent,
    UnrepresentableDistance,
    RealizationBudgetExceeded { required: u128, limit: usize },
}

impl fmt::Display for AxisGeometryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for AxisGeometryError {}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TableIndex(u64);

impl TableIndex {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn checked_add(self, delta: u64) -> Result<Self, AxisGeometryError> {
        self.0
            .checked_add(delta)
            .map(Self)
            .ok_or(AxisGeometryError::IndexOverflow)
    }

    pub fn checked_sub(self, delta: u64) -> Result<Self, AxisGeometryError> {
        self.0
            .checked_sub(delta)
            .map(Self)
            .ok_or(AxisGeometryError::IndexUnderflow)
    }
}

impl fmt::Display for TableIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisPosition {
    leading: TableIndex,
    intra_cell: f64,
}

impl AxisPosition {
    pub const START: Self = Self {
        leading: TableIndex::ZERO,
        intra_cell: 0.0,
    };

    pub fn new(leading: TableIndex, intra_cell: f64) -> Result<Self, AxisGeometryError> {
        if !intra_cell.is_finite() {
            return Err(AxisGeometryError::NonFiniteOffset);
        }
        if intra_cell < 0.0 {
            return Err(AxisGeometryError::NegativeOffset);
        }
        Ok(Self {
            leading,
            intra_cell,
        })
    }

    pub const fn leading(self) -> TableIndex {
        self.leading
    }

    pub const fn intra_cell(self) -> f64 {
        self.intra_cell
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridPosition {
    pub rows: AxisPosition,
    pub columns: AxisPosition,
}

impl GridPosition {
    pub const START: Self = Self {
        rows: AxisPosition::START,
        columns: AxisPosition::START,
    };
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AxisRange {
    start: TableIndex,
    end_exclusive: TableIndex,
}

impl AxisRange {
    pub fn new(start: TableIndex, end_exclusive: TableIndex) -> Result<Self, AxisGeometryError> {
        if end_exclusive < start {
            return Err(AxisGeometryError::InvalidRange);
        }
        Ok(Self {
            start,
            end_exclusive,
        })
    }

    pub fn from_u64(start: u64, end_exclusive: u64) -> Result<Self, AxisGeometryError> {
        Self::new(TableIndex::new(start), TableIndex::new(end_exclusive))
    }

    pub const fn start(self) -> TableIndex {
        self.start
    }

    pub const fn end_exclusive(self) -> TableIndex {
        self.end_exclusive
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end_exclusive
    }

    pub fn len(self) -> u64 {
        self.end_exclusive.get() - self.start.get()
    }

    pub fn contains(self, index: TableIndex) -> bool {
        self.start <= index && index < self.end_exclusive
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        let start = self.start.max(other.start);
        let end = self.end_exclusive.min(other.end_exclusive);
        (start < end).then_some(Self {
            start,
            end_exclusive: end,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CellRange {
    pub rows: AxisRange,
    pub columns: AxisRange,
}

impl CellRange {
    pub const fn new(rows: AxisRange, columns: AxisRange) -> Self {
        Self { rows, columns }
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        Some(Self {
            rows: self.rows.intersection(other.rows)?,
            columns: self.columns.intersection(other.columns)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_index_checked_arithmetic_never_wraps() {
        assert_eq!(TableIndex::new(7).checked_add(5).unwrap().get(), 12);
        assert_eq!(TableIndex::new(7).checked_sub(5).unwrap().get(), 2);
        assert_eq!(
            TableIndex::new(u64::MAX).checked_add(1),
            Err(AxisGeometryError::IndexOverflow)
        );
        assert_eq!(
            TableIndex::ZERO.checked_sub(1),
            Err(AxisGeometryError::IndexUnderflow)
        );
    }

    #[test]
    fn axis_position_rejects_invalid_local_offsets() {
        assert_eq!(
            AxisPosition::new(TableIndex::ZERO, f64::NAN),
            Err(AxisGeometryError::NonFiniteOffset)
        );
        assert_eq!(
            AxisPosition::new(TableIndex::ZERO, -0.25),
            Err(AxisGeometryError::NegativeOffset)
        );
    }

    #[test]
    fn half_open_ranges_work_at_u64_max_without_end_plus_one() {
        let range =
            AxisRange::new(TableIndex::new(u64::MAX - 1), TableIndex::new(u64::MAX)).unwrap();
        assert!(range.contains(TableIndex::new(u64::MAX - 1)));
        assert!(!range.contains(TableIndex::new(u64::MAX)));
        assert_eq!(range.len(), 1);
    }

    #[test]
    fn cell_range_intersection_is_two_dimensional() {
        let a = CellRange::new(
            AxisRange::from_u64(10, 20).unwrap(),
            AxisRange::from_u64(30, 40).unwrap(),
        );
        let b = CellRange::new(
            AxisRange::from_u64(15, 25).unwrap(),
            AxisRange::from_u64(0, 35).unwrap(),
        );
        assert_eq!(
            a.intersection(b),
            Some(CellRange::new(
                AxisRange::from_u64(15, 20).unwrap(),
                AxisRange::from_u64(30, 35).unwrap(),
            ))
        );
    }
}
