#![cfg(feature = "test-introspection")]

//! Boundary coverage for the source-first Table surface.

pub mod support;

use std::sync::Arc;

use kui::accessibility::AccessibilityRole;
use kui::composites::TableIndex;
use kui::layout::Size;
use kui_table::{
    ColumnCapabilities, ColumnWidth, RowHeight, SyntheticTableColumnSource,
    SyntheticTableDataSource, Table, TableColumnDescriptor, TableColumnSource, TableDataSource,
    TableStyle,
};

use support::{SourceFixture, TableHarnessExt};

#[test]
fn empty_axes_realize_only_the_axis_that_exists() {
    let empty = SourceFixture::new(0, 0);
    let mut empty_harness = empty.harness(Size::new(320.0, 180.0));
    empty_harness.pump();
    let diagnostics = empty_harness.table_diagnostics();
    assert_eq!(diagnostics.realized_rows, 0);
    assert_eq!(diagnostics.realized_header_cells, 0);
    assert_eq!(diagnostics.realized_body_cells, 0);

    let rows_only = SourceFixture::new(10, 0);
    let mut rows_only_harness = rows_only.harness(Size::new(320.0, 180.0));
    rows_only_harness.pump();
    let diagnostics = rows_only_harness.table_diagnostics();
    assert_eq!(diagnostics.realized_header_cells, 0);
    assert_eq!(diagnostics.realized_body_cells, 0);
    assert_eq!(
        diagnostics.source_row_reads, 0,
        "rows without any column/cell consumer must not trigger row-key projection",
    );

    let columns_only = SourceFixture::new(0, 10);
    let mut columns_only_harness = columns_only.harness(Size::new(320.0, 180.0));
    columns_only_harness.pump();
    let diagnostics = columns_only_harness.table_diagnostics();
    assert_eq!(diagnostics.realized_rows, 0);
    assert!(diagnostics.realized_header_cells > 0);
    assert_eq!(diagnostics.realized_body_cells, 0);
    assert!(
        columns_only_harness
            .query()
            .with_role(AccessibilityRole::ColumnHeader)
            .with_label("Column 0")
            .one()
            .bounds
            .is_some(),
        "zero rows must retain real projected column descriptors, not invalid header placeholders",
    );
}

#[test]
fn frozen_count_beyond_the_source_clamps_without_materializing_columns() {
    let fixture = SourceFixture::new(100, 4);
    let mut harness = fixture.frozen_harness(Size::new(160.0, 180.0), TableIndex::new(100));
    harness.pump();

    assert_eq!(
        harness.table_position().columns.leading(),
        TableIndex::new(4)
    );
    let demand = fixture.last_demand();
    assert!(demand.visible().regions().iter().all(|region| {
        region.columns.start() == TableIndex::ZERO
            && region.columns.end_exclusive() <= TableIndex::new(4)
    }));
}

#[test]
fn header_body_gap_is_explicit_geometry_and_invalid_values_are_rejected() {
    let without_gap = SourceFixture::new(3, 1);
    without_gap.publish_cell(TableIndex::ZERO, TableIndex::ZERO, "first-cell");
    let mut without_gap_harness = without_gap.harness(Size::new(160.0, 160.0));
    without_gap_harness.pump();
    let base_y = without_gap_harness
        .find_by_label("first-cell")
        .bounds
        .expect("the first source-backed cell exposes bounds")
        .top();

    let with_gap = SourceFixture::new(3, 1);
    with_gap.publish_cell(TableIndex::ZERO, TableIndex::ZERO, "first-cell");
    let mut with_gap_harness = with_gap.configured_harness(Size::new(160.0, 160.0), |table| {
        table
            .header_body_gap(17.0)
            .expect("positive header gap is valid")
    });
    with_gap_harness.pump();
    let shifted_y = with_gap_harness
        .find_by_label("first-cell")
        .bounds
        .expect("the first gapped cell exposes bounds")
        .top();
    assert_eq!(shifted_y - base_y, 17.0);

    let table = synthetic_table();
    assert!(table.header_body_gap(-1.0).is_err());
    assert!(synthetic_table().header_body_gap(f64::NAN).is_err());
}

#[test]
fn public_geometry_types_reject_non_renderable_values() {
    assert!(RowHeight::uniform(0.0).is_err());
    assert!(RowHeight::uniform(-1.0).is_err());
    assert!(RowHeight::estimated(f64::INFINITY).is_err());
    assert!(TableStyle::default().header_border_width(f32::NAN).is_err());
    assert!(TableStyle::default().header_border_width(-1.0).is_err());
}

fn synthetic_table() -> Table<&'static str, u64, u64> {
    let data: Arc<dyn TableDataSource<&'static str, u64, u64>> = Arc::new(
        SyntheticTableDataSource::new(TableIndex::new(1), "cell", |row| row.get()),
    );
    let columns: Arc<dyn TableColumnSource<&'static str, u64>> = Arc::new(
        SyntheticTableColumnSource::new(
            TableIndex::new(1),
            ColumnWidth::fixed(80.0).expect("test width is valid"),
            |column| {
                TableColumnDescriptor::text(
                    column.get(),
                    "Column",
                    ColumnWidth::fixed(80.0).expect("test width is valid"),
                    ColumnCapabilities::default(),
                )
            },
        )
        .expect("synthetic columns are valid"),
    );
    Table::new(data, columns)
}
