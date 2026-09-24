use kui::composites::{AxisRange, CellRange, TableIndex};
use smallvec::{SmallVec, smallvec};

/// A normalized, compact set of non-overlapping rectangular cell regions.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CellRegionSet {
    regions: SmallVec<[CellRange; 4]>,
}

impl CellRegionSet {
    pub fn add(&mut self, range: CellRange) {
        if is_empty(range) {
            return;
        }

        let mut uncovered: SmallVec<[CellRange; 4]> = smallvec![range];
        for selected in &self.regions {
            uncovered = uncovered
                .into_iter()
                .flat_map(|fragment| subtract(fragment, *selected))
                .collect::<SmallVec<_>>();
            if uncovered.is_empty() {
                return;
            }
        }
        self.regions.extend(uncovered);
        self.normalize();
    }

    pub fn remove(&mut self, range: CellRange) {
        if is_empty(range) {
            return;
        }
        self.regions = self
            .regions
            .drain(..)
            .flat_map(|selected| subtract(selected, range))
            .collect::<SmallVec<_>>();
        self.normalize();
    }

    pub fn toggle(&mut self, range: CellRange) {
        if is_empty(range) {
            return;
        }

        let mut uncovered: SmallVec<[CellRange; 4]> = smallvec![range];
        for selected in &self.regions {
            uncovered = uncovered
                .into_iter()
                .flat_map(|fragment| subtract(fragment, *selected))
                .collect::<SmallVec<_>>();
            if uncovered.is_empty() {
                break;
            }
        }

        self.remove(range);
        for fragment in uncovered {
            self.add(fragment);
        }
    }

    pub fn contains(&self, row: TableIndex, column: TableIndex) -> bool {
        self.regions
            .iter()
            .any(|range| range.rows.contains(row) && range.columns.contains(column))
    }

    pub fn clear(&mut self) {
        self.regions.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    pub fn regions(&self) -> &[CellRange] {
        &self.regions
    }

    fn normalize(&mut self) {
        loop {
            sort_regions(&mut self.regions);
            let horizontal = coalesce_horizontal(&mut self.regions);
            self.regions.sort_by_key(|range| {
                (
                    range.columns.start(),
                    range.columns.end_exclusive(),
                    range.rows.start(),
                    range.rows.end_exclusive(),
                )
            });
            let vertical = coalesce_vertical(&mut self.regions);
            if !horizontal && !vertical {
                break;
            }
        }
        sort_regions(&mut self.regions);
    }
}

fn is_empty(range: CellRange) -> bool {
    range.rows.is_empty() || range.columns.is_empty()
}

fn subtract(source: CellRange, cut: CellRange) -> SmallVec<[CellRange; 4]> {
    let Some(intersection) = source.intersection(cut) else {
        return smallvec![source];
    };

    let mut fragments = SmallVec::new();
    push_region(
        &mut fragments,
        source.rows.start(),
        intersection.rows.start(),
        source.columns.start(),
        source.columns.end_exclusive(),
    );
    push_region(
        &mut fragments,
        intersection.rows.end_exclusive(),
        source.rows.end_exclusive(),
        source.columns.start(),
        source.columns.end_exclusive(),
    );
    push_region(
        &mut fragments,
        intersection.rows.start(),
        intersection.rows.end_exclusive(),
        source.columns.start(),
        intersection.columns.start(),
    );
    push_region(
        &mut fragments,
        intersection.rows.start(),
        intersection.rows.end_exclusive(),
        intersection.columns.end_exclusive(),
        source.columns.end_exclusive(),
    );
    fragments
}

fn push_region(
    regions: &mut SmallVec<[CellRange; 4]>,
    row_start: TableIndex,
    row_end: TableIndex,
    column_start: TableIndex,
    column_end: TableIndex,
) {
    if row_start < row_end && column_start < column_end {
        regions.push(CellRange::new(
            AxisRange::new(row_start, row_end).expect("ordered row fragment"),
            AxisRange::new(column_start, column_end).expect("ordered column fragment"),
        ));
    }
}

fn coalesce_horizontal(regions: &mut SmallVec<[CellRange; 4]>) -> bool {
    let mut merged: SmallVec<[CellRange; 4]> = SmallVec::with_capacity(regions.len());
    let mut changed = false;
    for region in regions.drain(..) {
        if let Some(previous) = merged.last_mut()
            && previous.rows == region.rows
            && region.columns.start() <= previous.columns.end_exclusive()
        {
            previous.columns = AxisRange::new(
                previous.columns.start(),
                previous
                    .columns
                    .end_exclusive()
                    .max(region.columns.end_exclusive()),
            )
            .expect("ordered merged columns");
            changed = true;
        } else {
            merged.push(region);
        }
    }
    *regions = merged;
    changed
}

fn coalesce_vertical(regions: &mut SmallVec<[CellRange; 4]>) -> bool {
    let mut merged: SmallVec<[CellRange; 4]> = SmallVec::with_capacity(regions.len());
    let mut changed = false;
    for region in regions.drain(..) {
        if let Some(previous) = merged.last_mut()
            && previous.columns == region.columns
            && region.rows.start() <= previous.rows.end_exclusive()
        {
            previous.rows = AxisRange::new(
                previous.rows.start(),
                previous
                    .rows
                    .end_exclusive()
                    .max(region.rows.end_exclusive()),
            )
            .expect("ordered merged rows");
            changed = true;
        } else {
            merged.push(region);
        }
    }
    *regions = merged;
    changed
}

fn sort_regions(regions: &mut [CellRange]) {
    regions.sort_by_key(|range| {
        (
            range.rows.start(),
            range.rows.end_exclusive(),
            range.columns.start(),
            range.columns.end_exclusive(),
        )
    });
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SelectionRevisions {
    pub data_ordering: u64,
    pub data_universe: u64,
    pub column_order: u64,
    pub column_schema: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CellSelection {
    pub active: Option<(TableIndex, TableIndex)>,
    pub anchor: Option<(TableIndex, TableIndex)>,
    pub regions: CellRegionSet,
    pub revisions: SelectionRevisions,
}

impl CellSelection {
    pub fn regions(&self) -> &[CellRange] {
        self.regions.regions()
    }
}
