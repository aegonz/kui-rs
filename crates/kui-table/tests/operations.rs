#![cfg(feature = "test-introspection")]

//! Host-routed operation contracts against delayed controllable sources.

pub mod support;

use std::num::NonZeroU64;

use kui::accessibility::AccessibilityRole;
use kui::component::{AnyElement, EventTimestamp, InputEvent};
use kui::composites::{AxisPosition, GridPosition, TableIndex};
use kui::input::{Key, Modifiers, MouseButton, NamedKey};
use kui::layout::{Rect, Size};
use kui::state::Observable;
use kui::style::Paint;
use kui_table::testing::DeterministicIntentTokens;
use kui_table::{
    ColumnCapabilities, SortDirection, TableColumnSource, TableDataSource, TableElement,
    TableLoadState, TableStyle,
};

use support::operations::{OperationFixture, ReceiptBehavior};
use support::{InMemorySourceFixture, TableHarnessExt, TestRow, TestRowKey};

fn find_table(element: &dyn AnyElement) -> Option<&TableElement> {
    if let Some(table) = element.as_any().downcast_ref::<TableElement>() {
        return Some(table);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_table(child.as_ref()))
}

fn table(harness: &mut kui_test::Harness) -> &TableElement {
    find_table(
        harness
            .container_mut()
            .reconciler()
            .root()
            .expect("fixture has a root"),
    )
    .expect("fixture contains one TableElement")
}

fn table_position(harness: &mut kui_test::Harness) -> GridPosition {
    table(harness).position()
}

fn fixture_column_offset(position: GridPosition) -> f64 {
    position.columns.leading().get() as f64 * 80.0 + position.columns.intra_cell()
}

fn operation_indicator_rects(harness: &mut kui_test::Harness) -> Vec<Rect> {
    let color = TableStyle::default().sort_indicator_color();
    harness
        .snapshot()
        .rects()
        .into_iter()
        .filter(|primitive| primitive.fill == Some(Paint::Solid(color)))
        .map(kui::render::RectPrimitive::cached_aabb)
        .collect()
}

fn drag_resize(harness: &mut kui_test::Harness, from_x: f32, to_x: f32) {
    harness.mouse_down(MouseButton::Left, from_x, 15.0);
    assert!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .is_some(),
        "resize press acquires one host session",
    );
    harness.move_mouse(to_x, 15.0);
    harness.mouse_up(MouseButton::Left, to_x, 15.0);
}

#[test]
fn sortable_header_dispatches_one_stable_sort_then_commits_only_on_publication() {
    let fixture = OperationFixture::new(20, 3);
    let before_columns = fixture.columns.snapshot().revisions();
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();

    let press = harness.dispatch(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        modifiers: Modifiers::default(),
        x: 40.0,
        y: 15.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(press.is_handled());
    harness.mouse_up(MouseButton::Left, 40.0, 15.0);

    let requests = fixture.data.sort_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].token.get(), 1);
    assert_eq!(requests[0].descriptors.len(), 1);
    assert_eq!(requests[0].descriptors[0].column, 0);
    assert_eq!(
        requests[0].descriptors[0].direction,
        SortDirection::Ascending,
    );
    assert!(
        fixture.data.snapshot().committed_state().sort.is_empty(),
        "an accepted receipt is not a committed snapshot",
    );

    fixture.data.commit_last_sort();
    harness.pump();
    assert_eq!(
        fixture.data.snapshot().committed_state().sort[0],
        requests[0].descriptors[0],
    );
    assert_eq!(fixture.columns.snapshot().revisions(), before_columns);
}

#[test]
fn sortable_only_header_ignores_the_second_tap_of_a_double_click() {
    let fixture = OperationFixture::new(20, 3);
    fixture.columns.set_capabilities(ColumnCapabilities {
        sortable: true,
        ..ColumnCapabilities::default()
    });
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();

    harness.click_at(40.0, 15.0);
    harness.click_at(40.0, 15.0);

    assert_eq!(
        fixture.data.sort_requests().len(),
        1,
        "header sorting is a single-tap gesture, not a per-tap-count action",
    );
}

#[test]
fn accepted_resize_remains_previewed_until_its_stable_key_metrics_ack() {
    let fixture = OperationFixture::new(20, 3);
    let before = fixture.columns.snapshot().revisions();
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();

    drag_resize(&mut harness, 78.0, 118.0);
    let requests = fixture.columns.resize_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].column, 0);
    assert_eq!(requests[0].width, 120.0);
    assert_eq!(fixture.columns.snapshot().revisions(), before);
    assert!(table(&mut harness).has_pending_resize_preview());

    fixture.columns.commit_last_resize();
    harness.pump_until_idle();
    let committed = fixture.columns.snapshot();
    assert_eq!(committed.revisions().metrics, before.metrics + 1);
    assert_eq!(
        committed.metrics().extent_at(TableIndex::ZERO).unwrap(),
        120.0
    );
    assert!(!table(&mut harness).has_pending_resize_preview());
}

#[test]
fn active_and_operation_header_pin_owners_release_independently() {
    let fixture = OperationFixture::new(20, 3);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();

    harness.click_at(40.0, 44.0);
    let active_zero = table(&mut harness).diagnostics_snapshot();
    assert_eq!(active_zero.pinned_body_cells, 1);
    assert_eq!(active_zero.pinned_headers, 1);

    harness.mouse_down(MouseButton::Left, 78.0, 15.0);
    assert!(table(&mut harness).has_active_header_interaction());
    assert_eq!(
        table(&mut harness).diagnostics_snapshot().pinned_headers,
        1,
        "active-cell and resize owners for one stable key share one retained header",
    );
    harness.press_key(Key::Named(NamedKey::ArrowRight));
    let moved_during_resize = table(&mut harness).diagnostics_snapshot();
    assert_eq!(moved_during_resize.pinned_body_cells, 1);
    assert_eq!(
        moved_during_resize.pinned_headers, 2,
        "moving active focus must retain the old resize owner and add the new active owner",
    );
    harness.mouse_up(MouseButton::Left, 118.0, 15.0);
    assert!(!table(&mut harness).has_active_header_interaction());
    assert_eq!(
        table(&mut harness).diagnostics_snapshot().pinned_headers,
        1,
        "ending resize must release only its owner",
    );

    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(10.0, 15.0);
    assert!(table(&mut harness).has_active_header_interaction());
    assert_eq!(
        table(&mut harness).diagnostics_snapshot().pinned_headers,
        1,
        "active-cell and reorder owners for one stable key share one retained header",
    );
    harness.press_key(Key::Named(NamedKey::ArrowRight));
    let moved_during_reorder = table(&mut harness).diagnostics_snapshot();
    assert_eq!(moved_during_reorder.pinned_body_cells, 1);
    assert_eq!(moved_during_reorder.pinned_headers, 2);
    harness.mouse_up(MouseButton::Left, 10.0, 15.0);
    assert!(!table(&mut harness).has_active_header_interaction());
    assert_eq!(table(&mut harness).diagnostics_snapshot().pinned_headers, 1);
}

#[test]
fn active_resize_captures_exactly_one_committed_column_layout_per_table_layout() {
    let fixture = OperationFixture::new(20, 3);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 78.0, 15.0);
    assert!(table(&mut harness).has_active_header_interaction());

    let move_calls_before = fixture.columns.layout_calls();
    let move_diagnostics_before = harness.table_diagnostics();
    harness.move_mouse(118.0, 15.0);
    let move_diagnostics_after = harness.table_diagnostics();
    let move_layouts = move_diagnostics_after.column_layout_snapshot_reads
        - move_diagnostics_before.column_layout_snapshot_reads;
    assert_eq!(
        move_layouts, 1,
        "the pointer update drives one Table layout"
    );
    assert_eq!(
        fixture.columns.layout_calls() - move_calls_before,
        move_layouts,
        "resize preview must be derived from the retained committed layout",
    );

    let calls_before = fixture.columns.layout_calls();
    let diagnostics_before = harness.table_diagnostics();
    fixture.columns.commit_resize(0, 100.0);
    harness.pump();
    let diagnostics_after = harness.table_diagnostics();
    let table_layouts = diagnostics_after.column_layout_snapshot_reads
        - diagnostics_before.column_layout_snapshot_reads;

    assert_eq!(table_layouts, 1, "the regression drives one Table layout");
    assert_eq!(
        fixture.columns.layout_calls() - calls_before,
        table_layouts,
        "an active relevant resize must reuse that layout for observation and sparse preview",
    );
    harness.mouse_up(MouseButton::Left, 118.0, 15.0);
}

#[test]
fn resize_preview_and_commit_keep_header_body_aligned_without_remounting() {
    let fixture = OperationFixture::new(20, 3);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    let before = table(&mut harness).diagnostics_snapshot();
    let structural_before = harness.structural_version();

    drag_resize(&mut harness, 78.0, 118.0);
    let preview_header = harness
        .query()
        .with_role(AccessibilityRole::ColumnHeader)
        .with_label("Column 0")
        .one()
        .bounds
        .expect("resized header is realized");
    let preview_cell = harness
        .query()
        .with_label("cell")
        .all()
        .into_iter()
        .filter_map(|handle| handle.bounds)
        .min_by(|left, right| {
            left.top()
                .total_cmp(&right.top())
                .then_with(|| left.left().total_cmp(&right.left()))
        })
        .expect("top-left body cell is realized");
    assert_eq!(preview_header.left(), preview_cell.left());
    assert_eq!(preview_header.width(), preview_cell.width());
    let preview = table(&mut harness).diagnostics_snapshot();
    assert_eq!(preview.header_mounts, before.header_mounts);
    assert_eq!(preview.header_unmounts, before.header_unmounts);
    assert_eq!(preview.body_mounts, before.body_mounts);
    assert_eq!(preview.body_unmounts, before.body_unmounts);
    assert_eq!(harness.structural_version(), structural_before);

    fixture.columns.commit_last_resize();
    harness.pump_until_idle();
    let committed_header = harness
        .query()
        .with_role(AccessibilityRole::ColumnHeader)
        .with_label("Column 0")
        .one()
        .bounds
        .expect("committed header is realized");
    let committed_cell = harness
        .query()
        .with_label("cell")
        .all()
        .into_iter()
        .filter_map(|handle| handle.bounds)
        .min_by(|left, right| {
            left.top()
                .total_cmp(&right.top())
                .then_with(|| left.left().total_cmp(&right.left()))
        })
        .expect("committed top-left body cell is realized");
    assert_eq!(committed_header, preview_header);
    assert_eq!(committed_header.left(), committed_cell.left());
    assert_eq!(committed_header.width(), committed_cell.width());
    let committed = table(&mut harness).diagnostics_snapshot();
    assert_eq!(committed.header_mounts, before.header_mounts);
    assert_eq!(committed.body_mounts, before.body_mounts);
    assert_eq!(harness.structural_version(), structural_before);
}

#[test]
fn rejected_resize_restores_committed_geometry_immediately() {
    let fixture = OperationFixture::new(20, 3);
    fixture.columns.set_resize_behavior(ReceiptBehavior::Reject);
    let before = fixture.columns.snapshot().revisions();
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();

    drag_resize(&mut harness, 78.0, 118.0);
    harness.pump();
    assert_eq!(fixture.columns.resize_requests().len(), 1);
    assert_eq!(fixture.columns.snapshot().revisions(), before);
    assert_eq!(
        fixture
            .columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        80.0,
    );
    assert!(!table(&mut harness).has_pending_resize_preview());
    assert_eq!(
        harness
            .query()
            .with_role(AccessibilityRole::ColumnHeader)
            .with_label("Column 1")
            .one()
            .bounds
            .expect("second header has bounds")
            .left(),
        80.0,
        "rejection restores the committed header boundary",
    );
}

#[test]
fn reorder_and_metrics_coalescing_acknowledges_by_key_not_stale_index() {
    let fixture = OperationFixture::new(20, 3);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    drag_resize(&mut harness, 78.0, 118.0);
    assert!(table(&mut harness).has_pending_resize_preview());

    fixture.columns.publish_reorder(0, None);
    fixture.columns.commit_last_resize();
    harness.pump_until_idle();

    let snapshot = fixture.columns.snapshot();
    assert_eq!(
        snapshot.column_key(TableIndex::new(2)),
        TableLoadState::Ready(0),
    );
    assert_eq!(
        snapshot.metrics().extent_at(TableIndex::new(2)).unwrap(),
        120.0,
    );
    assert!(!table(&mut harness).has_pending_resize_preview());
}

#[test]
fn unrelated_metrics_do_not_ack_a_pending_resize() {
    let fixture = OperationFixture::new(20, 3);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    drag_resize(&mut harness, 78.0, 118.0);

    fixture.columns.commit_resize(1, 100.0);
    harness.pump_until_idle();
    assert!(
        table(&mut harness).has_pending_resize_preview(),
        "a different stable key cannot acknowledge the resize",
    );

    fixture.columns.commit_last_resize();
    harness.pump_until_idle();
    assert!(!table(&mut harness).has_pending_resize_preview());
}

#[test]
fn inverse_lookup_absence_and_source_replacement_cancel_without_late_dispatch() {
    let inverse = OperationFixture::new(20, 3);
    let mut harness = inverse.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(10.0, 15.0);
    inverse.columns.set_inverse_enabled(false);
    inverse.columns.publish_reorder(2, Some(0));
    harness.pump();
    assert!(!table(&mut harness).has_active_header_interaction());
    harness.mouse_up(MouseButton::Left, 10.0, 15.0);
    assert!(inverse.columns.reorder_requests().is_empty());

    let first = OperationFixture::new(20, 3);
    let replacement = OperationFixture::new(20, 3);
    let use_replacement = Observable::new(false);
    let mut harness = first.replacement_harness(
        &replacement,
        use_replacement.clone(),
        Size::new(320.0, 180.0),
    );
    harness.pump();
    drag_resize(&mut harness, 78.0, 118.0);
    assert!(table(&mut harness).has_pending_resize_preview());
    use_replacement.set(true);
    harness.pump();
    assert!(!table(&mut harness).has_pending_resize_preview());
    first.columns.commit_last_resize();
    assert!(
        !harness.has_any_pending_dirty_work(),
        "the replaced source cannot wake the new Table route",
    );
}

#[test]
fn same_source_schema_publication_ends_the_host_session_in_that_pump() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(319.0, 15.0);
    harness.pump_n(2);
    assert_eq!(harness.scheduler().registration_stats().layout, 1);
    assert!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .is_some(),
    );

    fixture.columns.publish_schema();
    harness.pump();

    assert!(!table(&mut harness).has_active_header_interaction());
    assert!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .is_none(),
        "layout-time model cancellation must immediately release host ownership",
    );
    harness.mouse_up(MouseButton::Left, 10.0, 15.0);
    assert!(fixture.columns.reorder_requests().is_empty());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(table(&mut harness).diagnostics_snapshot().pinned_headers, 0);
    let cancelled = table_position(&mut harness);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), cancelled);
}

#[test]
fn cross_segment_reorder_and_resize_click_are_zero_dispatch_noops() {
    let fixture = OperationFixture::new(20, 3);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();

    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(40.0, 15.0);
    harness.mouse_up(MouseButton::Left, 40.0, 15.0);
    assert!(fixture.columns.reorder_requests().is_empty());

    harness.click_at(78.0, 15.0);
    assert!(fixture.columns.resize_requests().is_empty());
    assert!(fixture.data.sort_requests().is_empty());

    harness.click_at(40.0, 15.0);
    assert_eq!(
        fixture.data.sort_requests()[0].token.get(),
        1,
        "no-op operations must not allocate an intent token",
    );
}

#[test]
fn mismatched_receipt_token_and_token_exhaustion_never_leave_ghost_state() {
    let mismatch = OperationFixture::new(20, 3);
    mismatch
        .columns
        .set_resize_behavior(ReceiptBehavior::MismatchedToken);
    let mut harness = mismatch.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    drag_resize(&mut harness, 78.0, 118.0);
    assert_eq!(mismatch.columns.resize_requests().len(), 1);
    assert!(!table(&mut harness).has_pending_resize_preview());
    assert!(!table(&mut harness).has_active_header_interaction());

    let exhausted_sort = OperationFixture::new(20, 3);
    let tokens = DeterministicIntentTokens::starting_at(NonZeroU64::new(u64::MAX).unwrap());
    let mut sort_harness = exhausted_sort.harness_with_tokens(Size::new(320.0, 180.0), 0, tokens);
    sort_harness.pump();
    sort_harness.click_at(40.0, 15.0);
    assert!(exhausted_sort.data.sort_requests().is_empty());

    let exhausted_resize = OperationFixture::new(20, 3);
    let tokens = DeterministicIntentTokens::starting_at(NonZeroU64::new(u64::MAX).unwrap());
    let mut resize_harness =
        exhausted_resize.harness_with_tokens(Size::new(320.0, 180.0), 0, tokens);
    resize_harness.pump();
    drag_resize(&mut resize_harness, 78.0, 118.0);
    assert!(exhausted_resize.columns.resize_requests().is_empty());
    assert!(!table(&mut resize_harness).has_pending_resize_preview());
    assert!(!table(&mut resize_harness).has_active_header_interaction());
}

#[test]
fn accepted_reorder_records_stable_boundaries_and_commits_on_publication() {
    let fixture = OperationFixture::new(20, 3);
    let before = fixture.columns.snapshot().revisions();
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(10.0, 15.0);
    harness.mouse_up(MouseButton::Left, 10.0, 15.0);

    let requests = fixture.columns.reorder_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].column, 1);
    assert_eq!(requests[0].before, Some(0));
    assert_eq!(fixture.columns.snapshot().revisions(), before);
    fixture.columns.commit_last_reorder();
    harness.pump();
    assert_eq!(
        fixture.columns.snapshot().column_key(TableIndex::ZERO),
        TableLoadState::Ready(1),
    );
}

#[test]
fn drop_indicator_moves_repaint_through_the_outcome_without_a_whole_tree_paint_clear() {
    let reordered = OperationFixture::new(20, 3);
    let mut harness = reordered.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(10.0, 15.0);
    let first = operation_indicator_rects(&mut harness);
    assert_eq!(
        first.len(),
        1,
        "active reorder paints one transient drop rail"
    );
    let overrides = harness.paint_clear_overrides();

    // Moving the drag to another boundary only moves the rail: a
    // paint-only change the Table reports through its event outcome. Its
    // frame keeps the scoped paint-flag clear and paints the moved rail.
    harness.move_mouse(170.0, 15.0);
    let moved = operation_indicator_rects(&mut harness);
    assert_eq!(moved.len(), 1);
    assert_ne!(
        moved[0].left(),
        first[0].left(),
        "the rail follows the drag"
    );
    assert_eq!(
        harness.paint_clear_overrides(),
        overrides,
        "a drop-indicator change must not force the whole-tree paint-flag clear",
    );

    harness.mouse_up(MouseButton::Left, 170.0, 15.0);
    assert!(operation_indicator_rects(&mut harness).is_empty());
}

#[test]
fn source_committed_sort_and_transient_drop_indicators_render_and_clear() {
    let sorted = OperationFixture::new(20, 3);
    let mut sorted_harness = sorted.harness(Size::new(320.0, 180.0), 0);
    sorted_harness.pump();
    assert!(operation_indicator_rects(&mut sorted_harness).is_empty());

    sorted_harness.click_at(40.0, 15.0);
    assert!(
        operation_indicator_rects(&mut sorted_harness).is_empty(),
        "accepted intent is not committed sort UI",
    );
    sorted.data.commit_last_sort();
    sorted_harness.pump();
    assert!(
        operation_indicator_rects(&mut sorted_harness)
            .iter()
            .all(|rect| rect.top() < 30.0),
    );
    assert!(!operation_indicator_rects(&mut sorted_harness).is_empty());

    // Ascending -> descending -> absent. The last source publication removes
    // every sort glyph; Table never retains optimistic indicator state.
    sorted_harness.click_at(40.0, 15.0);
    sorted.data.commit_last_sort();
    sorted_harness.pump();
    sorted_harness.click_at(40.0, 15.0);
    sorted.data.commit_last_sort();
    sorted_harness.pump();
    assert!(operation_indicator_rects(&mut sorted_harness).is_empty());

    let reordered = OperationFixture::new(20, 3);
    let mut reorder_harness = reordered.harness(Size::new(320.0, 180.0), 0);
    reorder_harness.pump();
    reorder_harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    reorder_harness.move_mouse(10.0, 15.0);
    assert!(
        !operation_indicator_rects(&mut reorder_harness).is_empty(),
        "active reorder paints one transient drop rail",
    );
    reorder_harness.mouse_up(MouseButton::Left, 10.0, 15.0);
    assert!(
        operation_indicator_rects(&mut reorder_harness).is_empty(),
        "pointer-up clears the drop rail before source publication",
    );
}

#[test]
fn reorder_edge_autoscroll_advances_only_the_authoritative_scrolling_band() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    let before = table_position(&mut harness);
    let frozen_x = harness
        .query()
        .with_role(AccessibilityRole::ColumnHeader)
        .with_label("Column 0")
        .one()
        .bounds
        .expect("frozen header is realized")
        .left();

    // Column 1 is the first scrolling header. Holding the captured drag in
    // the right edge zone must advance the authoritative scrolling body even
    // though no off-screen header is realized yet.
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(200.0, 15.0);
    assert!(!operation_indicator_rects(&mut harness).is_empty());
    harness.move_mouse(319.0, 15.0);
    let after_pointer_move = table_position(&mut harness);
    assert_eq!(harness.scheduler().registration_stats().layout, 1);
    assert_eq!(harness.scheduler().registration_stats().firing(), 1);
    harness.pump();
    let first_frame = table_position(&mut harness);
    assert!(fixture_column_offset(first_frame) > fixture_column_offset(after_pointer_move));
    harness.pump();
    assert_eq!(
        table_position(&mut harness),
        first_frame,
        "additional layouts at one animation timestamp must not create motion",
    );
    let mut previous = first_frame;
    for _ in 0..4 {
        harness.advance_time(std::time::Duration::from_millis(16));
        harness.pump();
        let current = table_position(&mut harness);
        assert!(
            fixture_column_offset(current) > fixture_column_offset(previous),
            "stationary edge autoscroll must advance monotonically every fake frame",
        );
        previous = current;
    }

    let after = table_position(&mut harness);
    assert_ne!(
        after.columns, before.columns,
        "edge autoscroll must move the authoritative scrolling column axis",
    );
    assert_ne!(
        after.columns, after_pointer_move.columns,
        "one stationary captured pointer must keep advancing on framework frames",
    );
    assert_eq!(after.rows, before.rows);
    assert!(table(&mut harness).has_active_header_interaction());
    assert_eq!(
        harness
            .query()
            .with_role(AccessibilityRole::ColumnHeader)
            .with_label("Column 0")
            .one()
            .bounds
            .expect("frozen header remains realized")
            .left(),
        frozen_x,
    );
    let diagnostics = table(&mut harness).diagnostics_snapshot();
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity);
    harness.move_mouse(40.0, 15.0);
    let frozen_exit = table_position(&mut harness);
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), frozen_exit);

    harness.move_mouse(319.0, 15.0);
    let first_reentry = table_position(&mut harness);
    harness.pump_n(2);
    assert!(
        fixture_column_offset(table_position(&mut harness)) > fixture_column_offset(first_reentry),
        "re-entering from the frozen segment must restart the frame loop",
    );

    harness.move_mouse(319.0, 80.0);
    let vertical_exit = table_position(&mut harness);
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), vertical_exit);

    harness.move_mouse(319.0, 15.0);
    let second_reentry = table_position(&mut harness);
    harness.pump_n(2);
    assert!(
        fixture_column_offset(table_position(&mut harness)) > fixture_column_offset(second_reentry),
        "vertical re-entry into the scrolling header must restart the frame loop",
    );
    harness.mouse_up(MouseButton::Left, 319.0, 15.0);
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);
    assert!(!table(&mut harness).has_active_header_interaction());
    assert_eq!(table(&mut harness).diagnostics_snapshot().pinned_headers, 0);
    assert!(operation_indicator_rects(&mut harness).is_empty());
    let released = table_position(&mut harness);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), released);
}

#[test]
fn reorder_edge_jitter_inside_drag_slop_sorts_without_scrolling_or_reordering() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    let before = table_position(&mut harness);

    // The origin is outside the resize grip and three pixels from the edge
    // zone. Moving exactly the slop enters the zone but remains a click.
    harness.mouse_down(MouseButton::Left, 286.0, 15.0);
    harness.move_mouse(289.0, 15.0);
    harness.pump_n(3);
    assert!(operation_indicator_rects(&mut harness).is_empty());
    harness.mouse_up(MouseButton::Left, 289.0, 15.0);

    assert_eq!(table_position(&mut harness), before);
    assert!(fixture.columns.reorder_requests().is_empty());
    assert_eq!(fixture.data.sort_requests().len(), 1);
}

#[test]
fn reorder_edge_window_blur_cancels_every_retained_and_frame_loop_effect() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(200.0, 15.0);
    harness.move_mouse(319.0, 15.0);
    harness.pump_n(2);
    assert!(table(&mut harness).has_active_header_interaction());
    assert_eq!(harness.scheduler().registration_stats().layout, 1);

    harness.dispatch(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    harness.pump();

    assert!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .is_none(),
    );
    assert!(!table(&mut harness).has_active_header_interaction());
    assert_eq!(table(&mut harness).diagnostics_snapshot().pinned_headers, 0);
    assert!(operation_indicator_rects(&mut harness).is_empty());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert!(fixture.columns.reorder_requests().is_empty());
    let cancelled = table_position(&mut harness);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), cancelled);
}

#[test]
fn reorder_edge_limit_self_stops_without_scanning_or_spinning() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    harness.set_table_position(GridPosition {
        rows: AxisPosition::START,
        columns: AxisPosition::new(TableIndex::new(999), 0.0).unwrap(),
    });
    harness.pump();
    let at_limit = table_position(&mut harness);

    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(319.0, 15.0);
    harness.pump_n(2);

    assert_eq!(table_position(&mut harness), at_limit);
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    let diagnostics = table(&mut harness).diagnostics_snapshot();
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), at_limit);

    harness.dispatch(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    harness.pump();
}

#[test]
fn reorder_left_edge_at_origin_self_stops_without_spinning() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    let at_origin = table_position(&mut harness);

    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(81.0, 15.0);
    harness.pump_n(2);

    assert_eq!(table_position(&mut harness), at_origin);
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), at_origin);
    harness.dispatch(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    harness.pump();
}

#[test]
fn reorder_autoscroll_rate_is_capped_by_the_scrolling_viewport() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(319.0, 15.0);
    let start = fixture_column_offset(table_position(&mut harness));

    // The scrolling band is 240 px wide. Fifteen 16 ms frames are 240 ms,
    // so the <= one viewport / 250 ms contract permits at most 230.4 px.
    harness.pump_n(15);
    let distance = fixture_column_offset(table_position(&mut harness)) - start;
    assert!(distance > 0.0);
    assert!(distance <= 230.4 + 0.01, "distance={distance}");

    harness.dispatch(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    harness.pump();
}

#[test]
fn active_autoscroll_retargets_against_fresh_order_before_committing_boundary() {
    let fixture = OperationFixture::new(20, 1_000);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 1);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(300.0, 15.0);
    harness.pump_n(3);

    fixture.columns.publish_reorder(20, Some(2));
    harness.pump();
    harness.pump_n(2);

    let position = table_position(&mut harness).columns;
    let cursor_in_scrolling_band = 300.0_f64 - 80.0;
    let target_delta = ((position.intra_cell() + cursor_in_scrolling_band) / 80.0).floor() as u64;
    let target = position.leading().checked_add(target_delta).unwrap();
    let target_left = target_delta as f64 * 80.0 - position.intra_cell();
    let boundary = if cursor_in_scrolling_band < target_left + 40.0 {
        target
    } else {
        target.checked_add(1).unwrap()
    };
    let snapshot = fixture.columns.snapshot();
    let expected_before = match snapshot.column_key(boundary) {
        TableLoadState::Ready(key) => Some(key),
        state => panic!("fresh drop boundary must resolve, got {state:?}"),
    };

    harness.mouse_up(MouseButton::Left, 300.0, 15.0);

    let requests = fixture.columns.reorder_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].column, 1);
    assert_eq!(
        requests[0].before, expected_before,
        "position={position:?} target={target:?} boundary={boundary:?}",
    );
}

#[test]
fn unmount_drops_an_active_reorder_autoscroll_ticker_and_host_session() {
    let fixture = OperationFixture::new(20, 1_000);
    let show = Observable::new(true);
    let mut harness = fixture.conditional_harness(show.clone(), Size::new(320.0, 180.0), 1);
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(319.0, 15.0);
    harness.pump_n(2);
    assert_eq!(harness.scheduler().registration_stats().layout, 1);

    show.set(false);
    harness.pump();

    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .is_none(),
    );
    assert!(fixture.columns.reorder_requests().is_empty());
    harness.pump_n(3);
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
}

#[test]
fn source_replacement_cancels_reorder_autoscroll_before_the_new_snapshot_layout() {
    let first = OperationFixture::new(20, 1_000);
    let replacement = OperationFixture::new(20, 1_000);
    let use_replacement = Observable::new(false);
    let mut harness = first.replacement_harness(
        &replacement,
        use_replacement.clone(),
        Size::new(320.0, 180.0),
    );
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(319.0, 15.0);
    harness.pump_n(2);
    assert_eq!(harness.scheduler().registration_stats().layout, 1);

    use_replacement.set(true);
    harness.pump();

    assert!(!table(&mut harness).has_active_header_interaction());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);
    assert!(first.columns.reorder_requests().is_empty());
    assert!(replacement.columns.reorder_requests().is_empty());
    let replaced = table_position(&mut harness);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), replaced);
}

#[test]
fn frozen_segment_change_cancels_reorder_autoscroll_and_host_capture() {
    let fixture = OperationFixture::new(20, 1_000);
    let frozen = Observable::new(1_u64);
    let mut harness = fixture.dynamic_frozen_harness(frozen.clone(), Size::new(320.0, 180.0));
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 15.0);
    harness.move_mouse(319.0, 15.0);
    harness.pump_n(2);
    assert_eq!(harness.scheduler().registration_stats().layout, 1);

    frozen.set(2);
    harness.pump();

    assert!(!table(&mut harness).has_active_header_interaction());
    assert!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .is_none(),
    );
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);
    assert!(fixture.columns.reorder_requests().is_empty());
    let changed = table_position(&mut harness);
    harness.pump_n(3);
    assert_eq!(table_position(&mut harness), changed);
}

#[test]
fn frozen_body_and_header_input_forward_once_to_the_authoritative_body() {
    let fixture = OperationFixture::new(100, 3);
    let mut harness = fixture.harness(Size::new(240.0, 180.0), 3);
    harness.pump();
    assert_eq!(table_position(&mut harness).rows, AxisPosition::START);

    harness.scroll(0.0, -28.0, 40.0, 80.0);
    assert_eq!(
        table_position(&mut harness).rows,
        AxisPosition::new(TableIndex::new(1), 0.0).unwrap(),
    );

    harness.pan_zoom_start(40.0, 15.0);
    harness.pan_zoom_update(0.0, -28.0, 0.0, 40.0, 15.0);
    harness.pan_zoom_end(40.0, 15.0);
    assert_eq!(
        table_position(&mut harness),
        GridPosition {
            rows: AxisPosition::new(TableIndex::new(2), 0.0).unwrap(),
            columns: AxisPosition::new(TableIndex::new(3), 0.0).unwrap(),
        },
    );
}

#[test]
fn body_cell_layouts_follow_realized_body_cells() {
    let fixture = OperationFixture::new(200, 6);
    let mut harness = fixture.harness(Size::new(320.0, 180.0), 0);
    harness.pump();
    let settled = harness.table_diagnostics();
    assert!(settled.realized_body_cells > 0);
    assert!(
        settled.body_cell_layouts >= settled.realized_body_cells,
        "the first layout visits every realized body cell at least once",
    );

    harness.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(1), 0.0).unwrap(),
        columns: AxisPosition::START,
    });
    harness.pump();
    let scrolled = harness.table_diagnostics();
    assert!(scrolled.body_cell_layouts > settled.body_cell_layouts);
}

#[test]
fn one_upsert_reconciles_only_its_cells() {
    // The dimensions of `body_cell_layouts_follow_realized_body_cells`: 200
    // rows of 6 columns at 320x180, so row 2 and four columns are realized.
    let fixture = InMemorySourceFixture::new_paused(200, 6);
    let mut harness = fixture.harness(Size::new(320.0, 180.0));
    harness.pump();
    let before = harness.table_diagnostics();
    fixture.upsert_inline([(TestRowKey::new(2), TestRow { ordinal: 1_002 })]);
    harness.pump();
    let after = harness.table_diagnostics();
    let reconciled = after.reconciled_body_cells - before.reconciled_body_cells;
    assert!(
        (1..=6).contains(&reconciled),
        "a one-row upsert reconciles at most that row's cells: {reconciled}"
    );
    assert_eq!(after.full_window_resets, before.full_window_resets);
}
