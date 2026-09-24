#![cfg(feature = "test-introspection")]

pub mod support;

use std::sync::{Arc, Mutex};

use kui::accessibility::{
    AccessibilityActionRequest, AccessibilityRevealAlignment, AccessibilityRole,
};
use kui::composites::{AxisPosition, AxisRange, CellRange, GridPosition, TableIndex};
use kui::layout::Size;
use kui::state::Observable;
use kui_table::{ColumnCapabilities, TableLoadState};

use support::operations::OperationFixture;
use support::{
    InMemorySourceFixture, SourceFixture, TableHarnessExt, TestColumnKey, TestRowKey,
    selection_revisions,
};

trait TableAccessibilityTreeExt {
    fn one_by_role(&self, role: AccessibilityRole) -> &accesskit::Node;
    fn count_by_role(&self, role: AccessibilityRole) -> usize;
}

impl TableAccessibilityTreeExt for accesskit::TreeUpdate {
    fn one_by_role(&self, role: AccessibilityRole) -> &accesskit::Node {
        let mut matches = self
            .nodes
            .iter()
            .filter_map(|(_, node)| (node.role() == role.to_accesskit()).then_some(node));
        let node = matches.next().expect("one matching accessibility node");
        assert!(
            matches.next().is_none(),
            "accessibility role must be unique"
        );
        node
    }

    fn count_by_role(&self, role: AccessibilityRole) -> usize {
        self.nodes
            .iter()
            .filter(|(_, node)| node.role() == role.to_accesskit())
            .count()
    }
}

#[test]
fn million_by_hundred_thousand_table_exposes_counts_but_only_realized_nodes() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();

    let tree = h.accessibility_tree();
    let table = tree.one_by_role(AccessibilityRole::Table);
    assert_eq!(table.row_count(), Some(1_000_000));
    assert_eq!(table.column_count(), Some(100_000));
    let diagnostics = h.table_diagnostics();
    assert!(
        tree.count_by_role(AccessibilityRole::Cell)
            + tree.count_by_role(AccessibilityRole::RowHeader)
            <= usize::try_from(diagnostics.realized_body_cells).unwrap()
    );
    assert!(
        tree.count_by_role(AccessibilityRole::ColumnHeader)
            <= usize::try_from(diagnostics.realized_header_cells).unwrap()
    );
}

#[test]
fn realized_headers_and_cells_publish_exact_table_semantics_without_query_io() {
    let fixture = SourceFixture::new(100, 20);
    fixture.set_column_capabilities(ColumnCapabilities {
        sortable: true,
        resize_bounds: None,
        reorderable: true,
        row_header: false,
    });
    let activations = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&activations);
    let mut h = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table.on_cell_activate({
            let captured = Arc::clone(&captured);
            move |context| captured.lock().unwrap().push(context)
        })
    });
    h.pump();
    let before = h.table_diagnostics();
    let tree = h.accessibility_tree();
    let after = h.table_diagnostics();
    assert_eq!(after.source_row_reads, before.source_row_reads);
    assert_eq!(after.source_cell_reads, before.source_cell_reads);
    assert_eq!(
        after.source_descriptor_reads,
        before.source_descriptor_reads
    );

    let header = tree
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| {
            node.role() == AccessibilityRole::ColumnHeader.to_accesskit()
                && node.column_index() == Some(0)
        })
        .expect("first realized column header");
    assert_eq!(header.label(), Some("Column 0"));
    assert!(header.supports_action(accesskit::Action::Click));

    let (cell_id, cell) = tree
        .nodes
        .iter()
        .find(|(_, node)| {
            node.role() == AccessibilityRole::Cell.to_accesskit()
                && node.row_index() == Some(0)
                && node.column_index() == Some(0)
        })
        .expect("first realized body cell");
    assert_eq!(cell.label(), Some("Column 0"));
    assert_eq!(cell.value(), Some("cell"));
    assert_eq!(cell.row_span(), Some(1));
    assert_eq!(cell.column_span(), Some(1));
    assert!(cell.supports_action(accesskit::Action::Click));

    let outcome = h
        .container_mut()
        .handle_accessibility_action(&accesskit::ActionRequest {
            action: accesskit::Action::Click,
            target_tree: accesskit::TreeId::ROOT,
            target_node: *cell_id,
            data: None,
        });
    assert!(outcome.is_handled());
    assert_eq!(
        activations.lock().unwrap().as_slice(),
        [kui_table::CellActionContext {
            row_key: TestRowKey::new(0),
            column_key: TestColumnKey::new(0),
            display_row: TableIndex::ZERO,
            display_column: TableIndex::ZERO,
            modifiers: kui::input::Modifiers::default(),
        }]
    );
}

#[test]
fn selected_and_active_cell_state_stays_live_through_retained_semantics() {
    let fixture = InMemorySourceFixture::new(100, 20);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();
    let revisions = selection_revisions(&fixture);
    fixture.selection().set_cell_range(
        revisions,
        CellRange::new(
            AxisRange::from_u64(1, 2).unwrap(),
            AxisRange::from_u64(2, 3).unwrap(),
        ),
    );
    h.focus_cell(1, 2);
    h.pump();

    let tree = h.accessibility_tree();
    let (cell_id, cell) = tree
        .nodes
        .iter()
        .find(|(_, node)| {
            node.role() == AccessibilityRole::Cell.to_accesskit()
                && node.row_index() == Some(1)
                && node.column_index() == Some(2)
        })
        .expect("selected active body cell");
    assert_eq!(cell.is_selected(), Some(true));
    assert_eq!(
        h.accessibility_focus(),
        kui::interaction::ElementId::from_raw(cell_id.0)
    );
}

#[test]
fn column_header_click_routes_through_the_standard_accesskit_action_path() {
    let fixture = OperationFixture::new(100, 20);
    fixture.columns.set_capabilities(ColumnCapabilities {
        sortable: true,
        ..ColumnCapabilities::default()
    });
    let mut h = fixture.harness(Size::new(480.0, 300.0), 0);
    h.pump();
    let header_id = h
        .accessibility_tree()
        .nodes
        .into_iter()
        .find_map(|(id, node)| {
            (node.role() == AccessibilityRole::ColumnHeader.to_accesskit()
                && node.column_index() == Some(0))
            .then_some(id)
        })
        .expect("first realized sortable header");

    let outcome = h
        .container_mut()
        .handle_accessibility_action(&accesskit::ActionRequest {
            action: accesskit::Action::Click,
            target_tree: accesskit::TreeId::ROOT,
            target_node: header_id,
            data: None,
        });

    assert!(outcome.is_handled());
    let requests = fixture.data.sort_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].descriptors.len(), 1);
    assert_eq!(requests[0].descriptors[0].column, 0);
}

#[test]
fn row_header_descriptor_projects_row_header_role() {
    let fixture = SourceFixture::new(100, 1);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    let mut h = fixture.configured_harness(Size::new(480.0, 300.0), |table| {
        table.on_row_activate(|_| {})
    });
    h.pump();
    let tree = h.accessibility_tree();
    let row_header = tree
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| {
            node.role() == AccessibilityRole::RowHeader.to_accesskit()
                && node.row_index() == Some(0)
                && node.column_index() == Some(0)
        })
        .expect("realized row header");
    assert_eq!(row_header.value(), Some("cell"));
    assert!(row_header.supports_action(accesskit::Action::Click));
}

#[test]
fn row_header_descriptor_keeps_row_header_role_while_cell_is_loading() {
    let fixture = SourceFixture::new(100, 1);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    fixture.set_cell_state(TableIndex::ZERO, TableIndex::ZERO, TableLoadState::Loading);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();

    let row_header = h
        .accessibility_tree()
        .nodes
        .into_iter()
        .find_map(|(_, node)| {
            (node.role() == AccessibilityRole::RowHeader.to_accesskit()
                && node.row_index() == Some(0)
                && node.column_index() == Some(0))
            .then_some(node)
        })
        .expect("loading cell in a declared row-header column");
    assert_eq!(row_header.label(), Some("Column 0"));
    assert_eq!(row_header.value(), Some("Loading"));
}

#[test]
fn active_cell_keeps_accessibility_id_through_recycle_and_reveal() {
    let fixture = SourceFixture::new(1_000, 1_000);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();
    h.focus_cell(2, 2);
    h.pump();
    let before = h.accessibility_id_for_cell(2, 2);
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(500), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(500), 0.0).unwrap(),
    });
    h.pump();
    h.reveal_active_table_cell();
    h.pump();
    assert_eq!(h.accessibility_id_for_cell(2, 2), before);
    assert_eq!(h.accessibility_focus(), before);
}

#[test]
fn accessibility_scroll_action_uses_the_anchored_table_path() {
    let fixture = SourceFixture::new(1_000_000, 10_000);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();
    h.dispatch_table_accessibility_request(AccessibilityActionRequest::ScrollDown);
    h.pump();
    assert!(h.table_position().rows.leading() > TableIndex::ZERO);
    let diagnostics = h.table_diagnostics();
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity);
}

#[test]
fn assistive_reveal_materializes_never_realized_deep_cell_and_header_only() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();
    assert!(!h.is_table_cell_realized(900_000, 90_000));
    h.dispatch_table_accessibility_request(AccessibilityActionRequest::RevealTableCell {
        row: 900_000,
        column: 90_000,
        alignment: AccessibilityRevealAlignment::Nearest,
    });
    h.pump();
    assert!(h.is_table_cell_realized(900_000, 90_000));
    assert!(h.is_table_header_realized(90_000));
    let diagnostics = h.table_diagnostics();
    let retained_header_capacity = h.retained_header_capacity();
    assert!(
        diagnostics.realized_body_cells
            <= diagnostics.retained_window_cell_capacity + diagnostics.pinned_body_cells
    );
    assert!(
        diagnostics.realized_header_cells
            <= u64::try_from(retained_header_capacity).unwrap() + diagnostics.pinned_headers
    );
    assert!(diagnostics.source_cell_reads <= diagnostics.retained_window_cell_capacity * 2);
}

#[test]
fn normalized_scroll_fraction_request_reaches_deep_coordinates_without_pixels() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let mut h = fixture.harness(Size::new(480.0, 300.0));
    h.pump();
    h.dispatch_table_accessibility_request(AccessibilityActionRequest::SetTableScrollFraction {
        x: 0.75,
        y: 0.9,
    });
    h.pump();
    let position = h.table_position();
    assert!(position.rows.leading().get() > 800_000);
    assert!(position.columns.leading().get() > 70_000);
    let table = h
        .accessibility_tree()
        .nodes
        .into_iter()
        .find_map(|(_, node)| {
            (node.role() == AccessibilityRole::Table.to_accesskit()).then_some(node)
        })
        .expect("Table accessibility node");
    assert!((table.scroll_y().unwrap() - 0.9).abs() < 1e-6);
    assert!((table.scroll_x().unwrap() - 0.75).abs() < 1e-6);
}

#[test]
fn action_availability_change_emits_accessibility_only_without_table_relayout() {
    let fixture = SourceFixture::new(100, 20);
    let enabled = Observable::new(false);
    let mut h = fixture.optional_action_harness(enabled.clone());
    h.pump();
    let before = h.table_diagnostics();
    let accessibility_builds = h.container_mut().a11y_tree_build_invocations();
    assert!(!h.accessibility_tree().nodes.iter().any(|(_, node)| {
        node.role() == AccessibilityRole::Cell.to_accesskit()
            && node.supports_action(accesskit::Action::Click)
    }));

    enabled.set(true);
    h.pump();

    let after = h.table_diagnostics();
    assert_eq!(after.full_layouts, before.full_layouts);
    assert_eq!(after.body_mounts, before.body_mounts);
    assert_eq!(after.body_unmounts, before.body_unmounts);
    assert_eq!(
        h.container_mut().a11y_tree_build_invocations(),
        accessibility_builds + 1,
    );
    assert!(h.accessibility_tree().nodes.iter().any(|(_, node)| {
        node.role() == AccessibilityRole::Cell.to_accesskit()
            && node.supports_action(accesskit::Action::Click)
    }));
}
