#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TableDiagnosticsSnapshot {
    pub realized_rows: u64,
    pub realized_body_cells: u64,
    pub realized_header_cells: u64,
    pub realized_frozen_body_cells: u64,
    pub realized_frozen_headers: u64,
    pub pinned_body_cells: u64,
    pub pinned_headers: u64,
    pub retained_window_cell_capacity: u64,
    pub header_mounts: u64,
    pub header_unmounts: u64,
    pub body_mounts: u64,
    pub body_unmounts: u64,
    /// `layout_child` calls on realized body cells, summed over every
    /// layout and over retired bodies.
    pub body_cell_layouts: u64,
    pub reconciled_body_cells: u64,
    pub source_row_reads: u64,
    pub source_cell_reads: u64,
    pub source_descriptor_reads: u64,
    pub range_invalidations: u64,
    pub full_window_resets: u64,
    pub full_layouts: u64,
    pub row_metric_publications: u64,
    pub column_metric_publications: u64,
    pub sparse_metric_nodes: u64,
    pub sparse_metric_updates: u64,
    pub row_axis_range_sum_lookups: u64,
    pub column_axis_range_sum_lookups: u64,
    pub column_layout_snapshot_reads: u64,
    pub anchor_corrections: u64,
    pub inbox_overflow_resets: u64,
    pub selection_regions: u64,
    pub selection_update_allocations: u64,
    pub selection_paint_quads: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TableHarnessDiagnostics {
    pub spatial_bulk_rebuilds: u64,
    pub table: TableDiagnosticsSnapshot,
}

impl core::ops::Deref for TableHarnessDiagnostics {
    type Target = TableDiagnosticsSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.table
    }
}
