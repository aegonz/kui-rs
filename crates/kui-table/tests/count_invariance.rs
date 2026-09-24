#![cfg(feature = "test-introspection")]

pub mod support;

use std::sync::Arc;

use kui::composites::{AxisPosition, AxisRange, CellRange, GridPosition, TableIndex};
use kui::layout::Size;
use kui::state::Observable;
use kui_table::testing::TableDiagnosticsProbe;
use kui_table::{
    RowHeight, SelectionRevisions, TableDiagnosticsSnapshot, TableSelectionController,
};

use support::{HeterogeneousWidthPattern, LargeCountTableFixture, SourceFixture, TableHarnessExt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CountCheckpoint {
    realized_rows: u64,
    realized_body_cells: u64,
    realized_header_cells: u64,
    retained_window_cell_capacity: u64,
    source_row_reads: u64,
    source_cell_reads: u64,
    source_descriptor_reads: u64,
    row_axis_range_sum_lookups: u64,
    column_axis_range_sum_lookups: u64,
}

impl From<TableDiagnosticsSnapshot> for CountCheckpoint {
    fn from(value: TableDiagnosticsSnapshot) -> Self {
        Self {
            realized_rows: value.realized_rows,
            realized_body_cells: value.realized_body_cells,
            realized_header_cells: value.realized_header_cells,
            retained_window_cell_capacity: value.retained_window_cell_capacity,
            source_row_reads: value.source_row_reads,
            source_cell_reads: value.source_cell_reads,
            source_descriptor_reads: value.source_descriptor_reads,
            row_axis_range_sum_lookups: value.row_axis_range_sum_lookups,
            column_axis_range_sum_lookups: value.column_axis_range_sum_lookups,
        }
    }
}

impl CountCheckpoint {
    fn assert_count_invariant_with(self, small: Self) {
        assert_eq!(self.realized_rows, small.realized_rows);
        assert_eq!(self.realized_body_cells, small.realized_body_cells);
        assert_eq!(self.realized_header_cells, small.realized_header_cells);
        assert_eq!(
            self.retained_window_cell_capacity,
            small.retained_window_cell_capacity
        );
        assert_eq!(self.source_row_reads, small.source_row_reads);
        assert_eq!(self.source_cell_reads, small.source_cell_reads);
        assert_eq!(self.source_descriptor_reads, small.source_descriptor_reads);
        assert!(
            self.row_axis_range_sum_lookups <= small.row_axis_range_sum_lookups + 1,
            "row queries: large={} small={}",
            self.row_axis_range_sum_lookups,
            small.row_axis_range_sum_lookups
        );
        assert!(
            self.column_axis_range_sum_lookups <= small.column_axis_range_sum_lookups + 1,
            "column queries: large={} small={}",
            self.column_axis_range_sum_lookups,
            small.column_axis_range_sum_lookups
        );
    }
}

fn run_count_invariance(rows: u64, columns: u64, deep: u64) -> Vec<CountCheckpoint> {
    let fixture = SourceFixture::new(rows, columns);
    let selection = Arc::new(TableSelectionController::new());
    let configured_selection = Arc::clone(&selection);
    let mut h = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table
            .row_height(RowHeight::uniform(24.0).unwrap())
            .selection_controller(Arc::clone(&configured_selection))
    });
    h.pump();
    let mut checkpoints = vec![h.table_diagnostics().table.into()];

    for (row, column) in [(2, 0), (5, 2), (deep, deep)] {
        h.set_table_position(GridPosition {
            rows: AxisPosition::new(TableIndex::new(row), 0.0).unwrap(),
            columns: AxisPosition::new(TableIndex::new(column), 0.0).unwrap(),
        });
        h.pump();
        checkpoints.push(h.table_diagnostics().table.into());
    }

    fixture.publish_cell(
        TableIndex::new(deep + 1),
        TableIndex::new(deep + 1),
        "changed",
    );
    h.pump();
    checkpoints.push(h.table_diagnostics().table.into());

    selection.set_cell_range(
        SelectionRevisions::default(),
        CellRange::new(
            AxisRange::from_u64(deep, deep + 2).unwrap(),
            AxisRange::from_u64(deep, deep + 2).unwrap(),
        ),
    );
    h.pump();
    checkpoints.push(h.table_diagnostics().table.into());
    checkpoints
}

#[test]
fn viewport_work_is_count_invariant_from_hundred_squared_to_billion_squared() {
    let small = run_count_invariance(100, 100, 50);
    let large = run_count_invariance(1_000_000_000, 1_000_000_000, 500_000_000);
    assert_eq!(large.len(), small.len());
    for (large, small) in large.into_iter().zip(small) {
        large.assert_count_invariant_with(small);
    }
}

#[test]
fn deep_large_count_navigation_keeps_diagnostics_viewport_bounded() {
    let fixture = SourceFixture::new(1_000_000_000, 1_000_000_000);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();
    let before = h.table_diagnostics();
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(900_000_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(800_000_000), 0.0).unwrap(),
    });
    h.pump();
    let after = h.table_diagnostics();
    let retained_header_capacity = h.retained_header_capacity();
    assert!(after.realized_body_cells <= after.retained_window_cell_capacity);
    assert!(
        after.realized_header_cells
            <= u64::try_from(retained_header_capacity).unwrap() + after.pinned_headers
    );
    assert!(after.source_row_reads - before.source_row_reads <= after.realized_rows + 2);
    assert!(
        after.row_axis_range_sum_lookups <= 64,
        "row queries: {}",
        after.row_axis_range_sum_lookups
    );
    assert!(
        after.column_axis_range_sum_lookups <= 64,
        "column queries: {}",
        after.column_axis_range_sum_lookups
    );
}

#[test]
fn frame_local_metric_diagnostics_do_not_accumulate_with_scroll_history() {
    let fixture = SourceFixture::new(1_000_000_000, 1_000_000_000);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();
    for step in 1..=200_u64 {
        h.set_table_position(GridPosition {
            rows: AxisPosition::new(TableIndex::new(step * 1_000_000), 0.0).unwrap(),
            columns: AxisPosition::new(TableIndex::new(step * 900_000), 0.0).unwrap(),
        });
        h.pump();
    }
    let diagnostics = h.table_diagnostics();
    assert!(diagnostics.sparse_metric_nodes <= 128);
    assert!(
        diagnostics.row_axis_range_sum_lookups <= 64,
        "row queries: {}",
        diagnostics.row_axis_range_sum_lookups
    );
    assert!(
        diagnostics.column_axis_range_sum_lookups <= 64,
        "column queries: {}",
        diagnostics.column_axis_range_sum_lookups
    );
}

#[test]
fn sparse_pre_anchor_row_measurements_do_not_scan_the_prefix() {
    let mut h = LargeCountTableFixture::synthetic(1_000_000_000, 1_000_000_000)
        .estimated_rows(24.0)
        .row_measurement_blocks([(899_999_960, vec![18.0, 31.0, 27.0, 40.0])])
        .deep_position(900_000_000, 800_000_000)
        .viewport(480.0, 300.0)
        .harness();
    h.pump();
    let before_position = h.table_position();
    let before = h.table_diagnostics();
    h.publish_row_measurements(&[(899_999_980, 36.0), (899_999_981, 12.0)]);
    h.pump();
    let diagnostics = h.table_diagnostics();
    assert!(diagnostics.sparse_metric_nodes <= 128);
    assert!(
        diagnostics.source_row_reads - before.source_row_reads <= diagnostics.realized_rows + 2
    );
    assert!(
        diagnostics.row_axis_range_sum_lookups <= 64,
        "row queries: {}",
        diagnostics.row_axis_range_sum_lookups
    );
    assert_eq!(
        h.table_position().rows.leading(),
        before_position.rows.leading()
    );
    assert!(diagnostics.anchor_corrections - before.anchor_corrections <= 1);
}

#[test]
fn heterogeneous_column_blocks_remain_window_bounded() {
    let mut h = LargeCountTableFixture::synthetic(1_000_000_000, 1_000_000_000)
        .source_backed_column_blocks(256, HeterogeneousWidthPattern::FixedFlexIntrinsic)
        .deep_position(900_000_000, 800_000_000)
        .viewport(480.0, 300.0)
        .harness();
    h.pump();
    let diagnostics = h.table_diagnostics();
    let retained_header_capacity = h.retained_header_capacity();
    assert!(diagnostics.source_descriptor_reads <= diagnostics.realized_header_cells + 2 * 256);
    assert!(diagnostics.column_axis_range_sum_lookups <= 64);
    assert!(
        diagnostics.realized_header_cells
            <= u64::try_from(retained_header_capacity).unwrap() + diagnostics.pinned_headers
    );
}

#[test]
fn intrinsic_corrections_are_monotonic_and_local() {
    let mut h = LargeCountTableFixture::synthetic(1_000_000_000, 1_000_000_000)
        .intrinsic_columns(80.0)
        .deep_position(900_000_000, 800_000_000)
        .viewport(480.0, 300.0)
        .harness();
    h.pump();
    let key = h.first_realized_intrinsic_column_key();
    let before_width = h.column_width(key);
    let before = h.table_diagnostics();
    h.submit_column_measurements(&[(key, before_width + 24.0)]);
    h.pump();
    let grown = h.column_width(key);
    h.submit_column_measurements(&[(key, before_width - 12.0)]);
    h.pump();
    let diagnostics = h.table_diagnostics();
    assert_eq!(h.column_width(key), grown);
    assert!(diagnostics.column_metric_publications - before.column_metric_publications <= 1);
    assert!(diagnostics.column_axis_range_sum_lookups <= 64);
}

#[test]
fn mixed_flex_minima_and_weights_use_constraint_layout_without_global_scan() {
    let mut h = LargeCountTableFixture::synthetic(1_000_000_000, 1_000_000_000)
        .source_backed_column_blocks(256, HeterogeneousWidthPattern::MixedFlexMinima)
        .deep_position(900_000_000, 800_000_000)
        .viewport(480.0, 300.0)
        .harness();
    h.pump();
    let diagnostics = h.table_diagnostics();
    assert!(diagnostics.column_layout_snapshot_reads <= 2);
    assert!(diagnostics.source_descriptor_reads <= diagnostics.realized_header_cells + 2 * 256);
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity);
}

#[test]
fn cross_crate_probe_publishes_the_complete_current_layout_snapshot() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let probe = TableDiagnosticsProbe::new();
    let configured_probe = probe.clone();
    let selection = Arc::new(TableSelectionController::new());
    let configured_selection = Arc::clone(&selection);
    let mut h = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table
            .selection_controller(Arc::clone(&configured_selection))
            .with_diagnostics_probe(configured_probe.clone())
    });
    h.pump();
    assert_eq!(probe.snapshot(), h.table_diagnostics().table);

    let before_paint_only = probe.snapshot();
    selection.set_cell_range(
        SelectionRevisions::default(),
        CellRange::new(
            AxisRange::from_u64(0, 3).unwrap(),
            AxisRange::from_u64(0, 3).unwrap(),
        ),
    );
    h.pump();
    let paint_only = h.table_diagnostics().table;
    assert_eq!(paint_only.full_layouts, before_paint_only.full_layouts);
    assert_eq!(paint_only.selection_regions, 1);
    assert!(paint_only.selection_paint_quads > 0);
    assert_eq!(probe.snapshot(), paint_only);

    h.focus_cell(2, 2);
    h.pump();
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(5_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(5_000), 0.0).unwrap(),
    });
    h.pump();

    let table = h.table_diagnostics().table;
    assert!(table.pinned_body_cells > 0);
    assert!(table.pinned_headers > 0);
    assert_eq!(probe.snapshot(), table);
}

#[test]
fn culled_zero_width_table_publishes_layout_probe_and_axis_queries_independently() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let probe = TableDiagnosticsProbe::new();
    let configured_probe = probe.clone();
    let mut h = fixture.configured_harness(Size::new(0.0, 300.0), move |table| {
        table
            .row_height(RowHeight::estimated(24.0).unwrap())
            .with_diagnostics_probe(configured_probe.clone())
    });

    h.pump();

    let table = h.table_diagnostics().table;
    assert!(table.full_layouts > 0);
    assert!(table.row_axis_range_sum_lookups > 0);
    assert_ne!(
        table.row_axis_range_sum_lookups, table.column_axis_range_sum_lookups,
        "row and column query work must come from their own metric lineages"
    );
    assert_eq!(probe.snapshot(), table);

    let _ = h.render();
    let repeated_culled_render = probe.snapshot();
    assert_eq!(repeated_culled_render.row_axis_range_sum_lookups, 0);
    assert_eq!(repeated_culled_render.column_axis_range_sum_lookups, 0);
}

#[test]
fn budget_blocked_render_clears_prior_selection_paint_metrics_before_probe_publish() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let probe = TableDiagnosticsProbe::new();
    let configured_probe = probe.clone();
    let selection = Arc::new(TableSelectionController::new());
    let configured_selection = Arc::clone(&selection);
    let budget = Observable::new(16_384_usize);
    let mut h = fixture.configured_budget_harness(
        Size::new(480.0, 300.0),
        TableIndex::ZERO,
        budget.clone(),
        move |table| {
            table
                .selection_controller(Arc::clone(&configured_selection))
                .with_diagnostics_probe(configured_probe.clone())
        },
    );
    h.pump();
    selection.set_cell_range(
        SelectionRevisions::default(),
        CellRange::new(
            AxisRange::from_u64(0, 3).unwrap(),
            AxisRange::from_u64(0, 3).unwrap(),
        ),
    );
    h.pump();
    assert_eq!(probe.snapshot().selection_regions, 1);
    assert!(probe.snapshot().selection_paint_quads > 0);

    budget.set(1);
    h.pump();

    let blocked = h.table_diagnostics().table;
    assert_eq!(blocked.selection_regions, 0);
    assert_eq!(blocked.selection_paint_quads, 0);
    assert_eq!(probe.snapshot(), blocked);
}

#[test]
fn repeated_paint_only_selection_frames_publish_current_queries_without_layout_carryover() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let probe = TableDiagnosticsProbe::new();
    let configured_probe = probe.clone();
    let selection = Arc::new(TableSelectionController::new());
    let configured_selection = Arc::clone(&selection);
    let mut h = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table
            .selection_controller(Arc::clone(&configured_selection))
            .with_diagnostics_probe(configured_probe.clone())
    });
    h.pump();
    let initial_layouts = probe.snapshot().full_layouts;

    for row in 0..8_u64 {
        selection.set_cell_range(
            SelectionRevisions::default(),
            CellRange::new(
                AxisRange::from_u64(row, row + 2).unwrap(),
                AxisRange::from_u64(0, 2).unwrap(),
            ),
        );
        h.pump();
        let frame = probe.snapshot();
        assert_eq!(frame.full_layouts, initial_layouts);
        assert_eq!(frame.row_axis_range_sum_lookups, 3);
        assert_eq!(frame.column_axis_range_sum_lookups, 3);
    }

    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(5_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(5_000), 0.0).unwrap(),
    });
    h.pump();
    let layout = probe.snapshot();
    assert!(layout.row_axis_range_sum_lookups <= 64);
    assert!(layout.column_axis_range_sum_lookups <= 64);
}
