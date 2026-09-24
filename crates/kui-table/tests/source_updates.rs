#![cfg(feature = "test-introspection")]

pub mod support;

use kui::composites::TableIndex;
use kui::layout::Size;

use support::{SourceFixture, TableHarnessExt};

#[test]
fn one_cell_publication_reconciles_only_that_realized_cell() {
    let fixture = SourceFixture::new(1_000_000, 1_000);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    let before = h.table_diagnostics();
    fixture.publish_cell(TableIndex::new(2), TableIndex::new(1), "changed");
    h.pump();
    let after = h.table_diagnostics();
    assert_eq!(
        after.reconciled_body_cells - before.reconciled_body_cells,
        1
    );
    assert_eq!(after.full_window_resets, before.full_window_resets);
}

#[test]
fn source_publication_targets_table_element_not_factory() {
    let fixture = SourceFixture::new(100, 10);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    let table_id = h.table_element_id();
    fixture.publish_cell(TableIndex::ZERO, TableIndex::ZERO, "new");
    assert!(h.is_layout_changed(table_id));
    assert!(h.is_paint_dirty(table_id));
    assert!(!h.is_rebuild_dirty(table_id));
}

#[test]
fn one_cell_publication_does_not_scan_the_logical_dimensions() {
    let fixture = SourceFixture::new(1_000_000, 1_000_000);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    let before = h.table_diagnostics();
    fixture.publish_cell(TableIndex::new(2), TableIndex::new(1), "changed");
    h.pump();
    let after = h.table_diagnostics();
    assert_eq!(
        after.source_descriptor_reads, before.source_descriptor_reads,
        "a cell publication must not read column descriptors"
    );
    assert_eq!(
        after.source_row_reads - before.source_row_reads,
        1,
        "a Cells publication reprojects only its one affected row key"
    );
    assert!(
        after.source_cell_reads - before.source_cell_reads <= before.realized_body_cells.max(1),
        "a targeted publication may revisit only the retained window"
    );
}
