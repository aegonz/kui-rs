#![cfg(feature = "bench-internals")]

pub mod support;

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kui::alloc_counter::{AllocSnapshot, SystemCountingAllocator};
use kui::component::AnyView;
use kui::composites::{AxisPosition, GridPosition, ScrollPhysics, ScrollbarVisibility, TableIndex};
use kui::layout::Size;
use kui_table::testing::DeterministicIntentTokens;
use kui_table::{RowHeight, Table, TableColumnSource, TableDataSource};
use kui_test::Harness;

use support::operations::OperationFixture;
use support::{HeterogeneousWidthPattern, LargeCountTableFixture, SourceFixture, TableHarnessExt};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

const VIEWPORT: Size = Size::new(800.0, 600.0);
const ROW_HEIGHT: f64 = 24.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WorkloadCheckpoint {
    realized_body_cells: u64,
    realized_header_cells: u64,
    retained_cell_slot_capacity: u64,
    retained_header_slot_capacity: usize,
    steady_allocations_per_frame: usize,
    steady_deallocations_per_frame: usize,
    steady_allocation_bytes_per_frame: usize,
    steady_deallocation_bytes_per_frame: usize,
    source_descriptor_reads: u64,
    column_layout_snapshot_reads: u64,
    root_factory_runs: usize,
}

fn run_counted_workload(rows: u64, columns: u64) -> WorkloadCheckpoint {
    let fixture = SourceFixture::new(rows, columns);
    let data = fixture.data_source();
    let columns_source = fixture.column_source();
    let root_factory_runs = Arc::new(AtomicUsize::new(0));
    let observed_root_factory_runs = Arc::clone(&root_factory_runs);
    let mut harness = Harness::builder()
        .size(VIEWPORT.width, VIEWPORT.height)
        .build(move || -> Box<dyn AnyView> {
            observed_root_factory_runs.fetch_add(1, Ordering::Relaxed);
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&columns_source))
                    .row_height(RowHeight::uniform(ROW_HEIGHT).unwrap())
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            )
        });
    harness.pump();

    for row in 1..=10 {
        harness.set_table_position(GridPosition {
            rows: AxisPosition::new(TableIndex::new(row), 0.0).unwrap(),
            columns: AxisPosition::START,
        });
        harness.pump();
    }
    for column in 1..=10 {
        harness.set_table_position(GridPosition {
            rows: AxisPosition::new(TableIndex::new(10), 0.0).unwrap(),
            columns: AxisPosition::new(TableIndex::new(column), 0.0).unwrap(),
        });
        harness.pump();
    }
    for offset in 1..=10 {
        harness.set_table_position(GridPosition {
            rows: AxisPosition::new(TableIndex::new(10 + offset), 0.0).unwrap(),
            columns: AxisPosition::new(TableIndex::new(10 + offset), 0.0).unwrap(),
        });
        harness.pump();
    }

    let deep_row = if rows > 900_000_050 { 900_000_000 } else { 50 };
    let deep_column = if columns > 900_000_050 {
        900_000_000
    } else {
        50
    };
    harness.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(deep_row), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(deep_column), 0.0).unwrap(),
    });
    harness.pump();
    harness.pump();

    let before = AllocSnapshot::current_thread();
    harness.pump();
    let allocations = AllocSnapshot::current_thread().delta_since(before);
    let retained_header_capacity = harness.retained_header_capacity();
    let diagnostics = harness.table_diagnostics().table;

    WorkloadCheckpoint {
        realized_body_cells: diagnostics.realized_body_cells,
        realized_header_cells: diagnostics.realized_header_cells,
        retained_cell_slot_capacity: diagnostics.retained_window_cell_capacity,
        retained_header_slot_capacity: retained_header_capacity,
        steady_allocations_per_frame: allocations.allocs,
        steady_deallocations_per_frame: allocations.deallocs,
        steady_allocation_bytes_per_frame: allocations.alloc_bytes,
        steady_deallocation_bytes_per_frame: allocations.dealloc_bytes,
        source_descriptor_reads: diagnostics.source_descriptor_reads,
        column_layout_snapshot_reads: diagnostics.column_layout_snapshot_reads,
        root_factory_runs: root_factory_runs.load(Ordering::Relaxed),
    }
}

#[test]
fn scale_changes_do_not_change_realization_or_frame_allocation_class() {
    let small = run_counted_workload(100, 100);
    let medium = run_counted_workload(1_000_000, 100_000);
    let huge = run_counted_workload(1_000_000_000, 1_000_000_000);

    assert_eq!(medium, small);
    assert_eq!(huge, small);
    assert_eq!(small.root_factory_runs, 1);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NonuniformCheckpoint {
    realized_body_cells: u64,
    realized_header_cells: u64,
    retained_cell_slot_capacity: u64,
    retained_header_slot_capacity: usize,
    steady_allocations_per_frame: usize,
    steady_deallocations_per_frame: usize,
    steady_allocation_bytes_per_frame: usize,
    steady_deallocation_bytes_per_frame: usize,
    sparse_metric_nodes: u64,
    source_descriptor_reads: u64,
    column_layout_snapshot_reads: u64,
    row_axis_range_sum_lookups: u64,
    column_axis_range_sum_lookups: u64,
}

fn run_nonuniform_workload(rows: u64, columns: u64) -> NonuniformCheckpoint {
    // Count invariance changes only the declared dimensions. Keeping the
    // position and sparse exceptions byte-for-byte identical isolates that
    // variable; the dedicated deep-jump workloads exercise distant anchors.
    let deep_row = 50;
    let deep_column = 50;
    let mut harness = LargeCountTableFixture::synthetic(rows, columns)
        .estimated_rows(ROW_HEIGHT)
        .row_measurement_blocks([(deep_row - 20, vec![18.0, 31.0, 27.0, 40.0, 22.0, 35.0])])
        .source_backed_column_blocks(256, HeterogeneousWidthPattern::FixedFlexIntrinsic)
        .deep_position(deep_row, deep_column)
        .viewport(VIEWPORT.width, VIEWPORT.height)
        .harness();
    harness.pump();
    harness.pump();

    let diagnostics_before = harness.table_diagnostics().table;
    let before = AllocSnapshot::current_thread();
    harness.pump();
    let allocations = AllocSnapshot::current_thread().delta_since(before);
    let retained_header_capacity = harness.retained_header_capacity();
    let diagnostics = harness.table_diagnostics().table;
    let source_descriptor_reads = diagnostics
        .source_descriptor_reads
        .saturating_sub(diagnostics_before.source_descriptor_reads);
    let column_layout_snapshot_reads = diagnostics
        .column_layout_snapshot_reads
        .saturating_sub(diagnostics_before.column_layout_snapshot_reads);

    assert!(diagnostics.sparse_metric_nodes <= 128);
    assert!(source_descriptor_reads <= diagnostics.realized_header_cells + 2 * 256);
    assert!(column_layout_snapshot_reads <= 2);
    assert!(diagnostics.row_axis_range_sum_lookups <= 64);
    assert!(diagnostics.column_axis_range_sum_lookups <= 64);

    NonuniformCheckpoint {
        realized_body_cells: diagnostics.realized_body_cells,
        realized_header_cells: diagnostics.realized_header_cells,
        retained_cell_slot_capacity: diagnostics.retained_window_cell_capacity,
        retained_header_slot_capacity: retained_header_capacity,
        steady_allocations_per_frame: allocations.allocs,
        steady_deallocations_per_frame: allocations.deallocs,
        steady_allocation_bytes_per_frame: allocations.alloc_bytes,
        steady_deallocation_bytes_per_frame: allocations.dealloc_bytes,
        sparse_metric_nodes: diagnostics.sparse_metric_nodes,
        source_descriptor_reads,
        column_layout_snapshot_reads,
        row_axis_range_sum_lookups: diagnostics.row_axis_range_sum_lookups,
        column_axis_range_sum_lookups: diagnostics.column_axis_range_sum_lookups,
    }
}

#[test]
fn nonuniform_scale_changes_keep_sparse_metrics_and_descriptor_reads_bounded() {
    let small = run_nonuniform_workload(100, 100);
    let medium = run_nonuniform_workload(1_000_000, 100_000);
    let huge = run_nonuniform_workload(1_000_000_000, 1_000_000_000);

    assert_eq!(medium, small);
    assert_eq!(huge, small);
}

#[test]
fn source_publish_and_operations_touch_only_intersecting_realized_cells() {
    let source_fixture = SourceFixture::new(1_000_000, 100_000);
    let source_data = source_fixture.data_source();
    let source_columns = source_fixture.column_source();
    let source_root_runs = Arc::new(AtomicUsize::new(0));
    let observed_source_root_runs = Arc::clone(&source_root_runs);
    let mut source_harness = Harness::builder()
        .size(VIEWPORT.width, VIEWPORT.height)
        .build(move || -> Box<dyn AnyView> {
            observed_source_root_runs.fetch_add(1, Ordering::Relaxed);
            Box::new(
                Table::new(Arc::clone(&source_data), Arc::clone(&source_columns))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            )
        });
    source_harness.pump();
    let before_publish = source_harness.table_diagnostics().table;
    source_fixture.publish_cell(TableIndex::new(2), TableIndex::new(1), "changed");
    source_harness.pump();
    let after_publish = source_harness.table_diagnostics().table;
    assert_eq!(
        after_publish.reconciled_body_cells - before_publish.reconciled_body_cells,
        1
    );
    assert_eq!(source_root_runs.load(Ordering::Relaxed), 1);

    let operations = OperationFixture::new(1_000_000, 100_000);
    let operation_data: Arc<dyn TableDataSource<String, u64, u64>> = operations.data.clone();
    let operation_columns: Arc<dyn TableColumnSource<String, u64>> = operations.columns.clone();
    let operation_root_runs = Arc::new(AtomicUsize::new(0));
    let observed_operation_root_runs = Arc::clone(&operation_root_runs);
    let mut operation_harness = Harness::builder()
        .size(VIEWPORT.width, VIEWPORT.height)
        .build(move || -> Box<dyn AnyView> {
            observed_operation_root_runs.fetch_add(1, Ordering::Relaxed);
            Box::new(
                Table::new(Arc::clone(&operation_data), Arc::clone(&operation_columns))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .with_intent_tokens(DeterministicIntentTokens::starting_at(
                        NonZeroU64::new(1).unwrap(),
                    )),
            )
        });
    operation_harness.pump();
    let operations_before = operation_harness.table_diagnostics().table;

    operation_harness.mouse_down(kui::input::MouseButton::Left, 78.0, 15.0);
    operation_harness.move_mouse(118.0, 15.0);
    operation_harness.mouse_up(kui::input::MouseButton::Left, 118.0, 15.0);
    assert_eq!(operations.columns.resize_requests().len(), 1);
    operations.columns.commit_last_resize();
    operation_harness.pump_until_idle();
    let after_resize = operation_harness.table_diagnostics().table;

    operation_harness.mouse_down(kui::input::MouseButton::Left, 160.0, 15.0);
    operation_harness.move_mouse(10.0, 15.0);
    operation_harness.mouse_up(kui::input::MouseButton::Left, 10.0, 15.0);
    assert_eq!(operations.columns.reorder_requests().len(), 1);
    operations.columns.commit_last_reorder();
    operation_harness.pump_until_idle();
    let after_reorder = operation_harness.table_diagnostics().table;

    assert!(
        after_resize.reconciled_body_cells - operations_before.reconciled_body_cells
            <= operations_before.retained_window_cell_capacity
    );
    assert!(
        after_reorder.reconciled_body_cells - after_resize.reconciled_body_cells
            <= after_resize.retained_window_cell_capacity
    );
    assert_eq!(operation_root_runs.load(Ordering::Relaxed), 1);
}
