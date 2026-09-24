#![cfg(feature = "test-introspection")]

pub mod support;

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use kui::composites::{AxisPosition, AxisRange, CellRange, GridPosition, TableIndex};
use kui::input::MouseButton;
use kui::layout::Size;
use kui::state::Observable;
use kui_table::{ChangedColumns, DataChangeKind, TableErrorKind};
use smallvec::smallvec;

use support::{InMemorySourceFixture, SourceFixture, TableHarnessExt, selection_revisions};

fn pump_until_in_memory_demand_is_within(
    harness: &mut kui_test::Harness,
    fixture: &InMemorySourceFixture,
    row_count: TableIndex,
) {
    for _ in 0..1_000 {
        harness.pump();
        if fixture
            .last_demand()
            .visible()
            .regions()
            .iter()
            .all(|region| region.rows.end_exclusive() <= row_count)
        {
            return;
        }
        std::thread::yield_now();
    }
    panic!("Table demand did not observe the committed in-memory row bound {row_count:?}");
}

#[test]
fn unmount_drops_source_subscriptions_and_demand_lease() {
    let fixture = SourceFixture::new(100, 10);
    let show = Observable::new(true);
    let mut h = fixture.conditional_harness(show.clone());
    h.pump();
    assert_eq!(fixture.subscription_count(), 2);
    assert_eq!(fixture.active_demand_count(), 1);
    show.set(false);
    h.pump();
    assert_eq!(fixture.subscription_count(), 0);
    assert_eq!(fixture.active_demand_count(), 0);
    fixture.publish_cell(TableIndex::ZERO, TableIndex::ZERO, "after unmount");
    assert!(!h.has_any_pending_dirty_work());
}

#[test]
fn unmount_during_selection_drag_releases_session_ticker_pins_and_routes() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let show = Observable::new(true);
    let mut harness = fixture.conditional_harness(show.clone());
    harness.pump();
    harness.mouse_down(MouseButton::Left, 200.0, 100.0);
    harness.move_mouse(360.0, 235.0);
    assert!(harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 1);
    let active = harness.table_diagnostics();
    assert_eq!(active.pinned_body_cells, 1);
    assert_eq!(active.pinned_headers, 1);

    show.set(false);
    harness.pump();

    assert!(!harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert_eq!(fixture.subscription_count(), 0);
    assert_eq!(fixture.active_demand_count(), 0);
}

#[test]
fn remount_recaptures_source_state_mutated_while_detached() {
    let fixture = SourceFixture::new(100, 10);
    let show = Observable::new(true);
    let mut h = fixture.conditional_harness(show.clone());
    h.pump();
    h.snapshot().assert_not_contains_text("detached mutation");

    show.set(false);
    h.pump();
    assert_eq!(fixture.subscription_count(), 0);
    assert_eq!(fixture.active_demand_count(), 0);

    fixture.publish_cell(TableIndex::ZERO, TableIndex::ZERO, "detached mutation");
    assert!(
        !h.has_any_pending_dirty_work(),
        "a detached source has no callback route that can wake the old tree"
    );

    show.set(true);
    h.pump();
    assert_eq!(fixture.subscription_count(), 2);
    assert_eq!(fixture.active_demand_count(), 1);
    h.snapshot().assert_contains_text("detached mutation");
}

#[test]
fn wrong_domain_source_publications_surface_invalid_source_errors() {
    let data_mismatch = SourceFixture::new(100, 10);
    let data_errors = Arc::new(Mutex::new(Vec::new()));
    let mut data_harness = data_mismatch.error_recording_harness(Arc::clone(&data_errors));
    data_harness.pump();
    assert!(data_errors.lock().expect("error log poisoned").is_empty());

    data_mismatch.publish_column_change_on_data_stream();
    data_harness.pump();
    assert!(
        data_errors
            .lock()
            .expect("error log poisoned")
            .iter()
            .any(|error| {
                error.kind == TableErrorKind::InvalidSource
                    && error.message.contains("data source binding")
            }),
        "a column-domain publication from the data source must become a visible InvalidSource"
    );

    let column_mismatch = SourceFixture::new(100, 10);
    let column_errors = Arc::new(Mutex::new(Vec::new()));
    let mut column_harness = column_mismatch.error_recording_harness(Arc::clone(&column_errors));
    column_harness.pump();
    assert!(column_errors.lock().expect("error log poisoned").is_empty());

    column_mismatch.publish_data_change_on_column_stream();
    column_harness.pump();
    assert!(
        column_errors
            .lock()
            .expect("error log poisoned")
            .iter()
            .any(|error| {
                error.kind == TableErrorKind::InvalidSource
                    && error.message.contains("column source binding")
            }),
        "a data-domain publication from the column source must become a visible InvalidSource"
    );
}

#[test]
fn callback_captured_before_unmount_is_rejected_by_the_retired_route_epoch() {
    let fixture = SourceFixture::new(100, 10);
    let show = Observable::new(true);
    let mut h = fixture.conditional_harness(show.clone());
    h.pump();
    let pending =
        fixture.prepare_cell_publication(TableIndex::ZERO, TableIndex::ZERO, "racing unmount");
    show.set(false);
    h.pump();
    assert!(!h.has_any_pending_dirty_work());
    pending.dispatch();
    assert!(!h.has_any_pending_dirty_work());
}

#[test]
fn callback_from_replaced_source_cannot_dirty_the_rebound_table() {
    let original = SourceFixture::new(100, 10);
    let replacement = SourceFixture::new(200, 20);
    let use_replacement = Observable::new(false);
    let mut h = original.replacement_harness(&replacement, use_replacement.clone());
    h.pump();
    let pending =
        original.prepare_cell_publication(TableIndex::ZERO, TableIndex::ZERO, "racing replacement");
    use_replacement.set(true);
    h.pump();
    assert_eq!(original.subscription_count(), 0);
    assert_eq!(original.active_demand_count(), 0);
    assert_eq!(replacement.subscription_count(), 2);
    assert_eq!(replacement.active_demand_count(), 1);
    assert!(!h.has_any_pending_dirty_work());
    pending.dispatch();
    assert!(!h.has_any_pending_dirty_work());
}

#[test]
fn notification_overflow_coalesces_to_visible_reset() {
    let fixture = SourceFixture::new(1_000, 100);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    fixture.publish_without_pumping(100, |sequence| DataChangeKind::Cells {
        rows: smallvec![AxisRange::from_u64(sequence, sequence + 1).unwrap()],
        columns: ChangedColumns::Keys(smallvec![support::TestColumnKey::new(0)]),
    });
    h.pump();
    let diagnostics = h.table_diagnostics();
    assert_eq!(diagnostics.inbox_overflow_resets, 1);
    assert!(diagnostics.reconciled_body_cells <= diagnostics.realized_body_cells);
}

#[test]
fn change_newer_than_the_captured_snapshot_is_deferred_to_the_next_frame() {
    let fixture = SourceFixture::new(1_000, 100);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    let before = h.table_diagnostics();
    fixture.publish_cell_after_next_snapshot_capture(
        TableIndex::new(2),
        TableIndex::new(1),
        "capture race",
    );
    let position = h.table_position();
    h.set_table_position(position);
    h.pump();
    let deferred = h.table_diagnostics();
    assert_eq!(
        deferred.reconciled_body_cells, before.reconciled_body_cells,
        "a change may not be applied against the older captured snapshot"
    );
    assert!(
        h.has_any_pending_dirty_work(),
        "deferral must explicitly schedule the next attributed frame"
    );
    h.pump();
    let after = h.table_diagnostics();
    assert_eq!(
        after.reconciled_body_cells - before.reconciled_body_cells,
        1
    );
}

#[test]
fn dimension_shrink_clamps_anchor_focus_and_demand_in_one_layout() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(900_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(90_000), 0.0).unwrap(),
    });
    h.focus_cell(900_000, 90_000);
    fixture.publish_dimensions(10, 5);
    h.pump();
    assert!(h.table_position().rows.leading() < TableIndex::new(10));
    assert!(h.table_position().columns.leading() < TableIndex::new(5));
    assert_eq!(
        h.active_table_cell(),
        Some((TableIndex::new(9), TableIndex::new(4)))
    );
    let demand = fixture.last_demand();
    assert!(demand.visible().regions().iter().all(|region| {
        region.rows.end_exclusive() <= TableIndex::new(10)
            && region.columns.end_exclusive() <= TableIndex::new(5)
    }));
}

#[test]
fn programmatic_focus_routes_through_the_bound_selection_controller() {
    let fixture = InMemorySourceFixture::new(100, 8);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();

    h.focus_cell(17, 5);

    let snapshot = fixture.selection().snapshot();
    assert_eq!(
        snapshot.cells.active,
        Some((TableIndex::new(17), TableIndex::new(5))),
    );
    assert_eq!(snapshot.cells.revisions, selection_revisions(&fixture));
    assert_eq!(
        h.active_table_cell(),
        Some((TableIndex::new(17), TableIndex::new(5))),
    );
    assert!(
        h.has_any_pending_dirty_work(),
        "the controller publication must schedule paint and semantic refresh",
    );
}

#[test]
fn filter_or_page_publication_clamps_anchor_and_reconciles_selection_revisions() {
    let fixture = InMemorySourceFixture::new(1_000, 8);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(900), 0.0).unwrap(),
        columns: AxisPosition::START,
    });
    fixture
        .selection()
        .select_all(fixture.data_revisions().universe);
    fixture.selection().set_cell_range(
        selection_revisions(&fixture),
        CellRange::new(
            AxisRange::from_u64(800, 950).unwrap(),
            AxisRange::from_u64(0, 2).unwrap(),
        ),
    );
    fixture.request_filter_and_wait(|row| row.ordinal < 10);
    pump_until_in_memory_demand_is_within(&mut h, &fixture, TableIndex::new(10));
    assert!(h.table_position().rows.leading() < TableIndex::new(10));
    assert_eq!(
        fixture
            .selection()
            .snapshot()
            .rows
            .all_except_universe_revision(),
        None
    );
    assert!(fixture.selection().snapshot().cells.regions().is_empty());
    fixture.request_page_and_wait(0, NonZeroU64::new(5).unwrap());
    pump_until_in_memory_demand_is_within(&mut h, &fixture, TableIndex::new(5));
    assert!(h.table_position().rows.leading() < TableIndex::new(5));
    assert!(
        fixture
            .last_demand()
            .visible()
            .regions()
            .iter()
            .all(|region| { region.rows.end_exclusive() <= TableIndex::new(5) })
    );
}

#[test]
fn same_source_rebuild_keeps_exactly_one_subscription_and_demand_lease() {
    let fixture = SourceFixture::new(100, 10);
    let presentation_tick = Observable::new(0_u64);
    let mut h = fixture.rebuilding_harness(presentation_tick.clone());
    h.pump();
    let before = h.table_diagnostics();
    assert_eq!(fixture.subscription_count(), 2);
    assert_eq!(fixture.active_demand_count(), 1);
    presentation_tick.set(1);
    h.pump();
    let after = h.table_diagnostics();
    assert_eq!(fixture.subscription_count(), 2);
    assert_eq!(fixture.active_demand_count(), 1);
    assert_eq!(after.full_layouts, before.full_layouts);
    assert_eq!(after.source_row_reads, before.source_row_reads);
    assert_eq!(after.source_cell_reads, before.source_cell_reads);
    assert_eq!(
        after.source_descriptor_reads,
        before.source_descriptor_reads
    );
    assert_eq!(after.spatial_bulk_rebuilds, before.spatial_bulk_rebuilds);
    assert_eq!(
        after.full_window_resets, before.full_window_resets,
        "reconstructing default presentation policy must preserve retained cells"
    );
}

#[test]
fn same_source_action_replacement_refreshes_dispatch_without_reset_or_remount() {
    let fixture = SourceFixture::new(100, 10);
    let generation = Observable::new(0_u64);
    let activations = Arc::new(Mutex::new(Vec::new()));
    let mut h = fixture.action_rebuilding_harness(generation.clone(), Arc::clone(&activations));
    h.pump();
    h.click_at(40.0, 44.0);
    assert_eq!(*activations.lock().expect("activation log poisoned"), [0]);
    let before = h.table_diagnostics();

    generation.set(1);
    h.pump();
    let after = h.table_diagnostics();
    assert_eq!(fixture.subscription_count(), 2);
    assert_eq!(fixture.active_demand_count(), 1);
    assert_eq!(after.full_window_resets, before.full_window_resets);
    assert_eq!(after.body_mounts, before.body_mounts);
    assert_eq!(after.body_unmounts, before.body_unmounts);
    let (physics, visibility, always_children) = h.table_body_configuration();
    assert!(physics.enabled);
    assert_eq!(physics.friction, 9.0);
    assert_eq!(visibility, kui::composites::ScrollbarVisibility::Always);
    assert_eq!(
        always_children,
        usize::try_from(after.realized_body_cells).expect("fixture realized count fits usize") + 2,
        "Always mounts one scrollbar per authoritative axis"
    );

    h.click_at(40.0, 44.0);
    assert_eq!(
        *activations.lock().expect("activation log poisoned"),
        [0, 1],
        "the retained cell must dispatch through the replacement closure"
    );

    generation.set(2);
    h.pump();
    let hidden = h.table_diagnostics();
    let (physics, visibility, hidden_children) = h.table_body_configuration();
    assert!(!physics.enabled);
    assert_eq!(visibility, kui::composites::ScrollbarVisibility::Hidden);
    assert_eq!(
        hidden_children,
        usize::try_from(hidden.realized_body_cells).expect("fixture realized count fits usize"),
        "Hidden eagerly removes both retained scrollbar nodes"
    );
    h.click_at(40.0, 44.0);
    assert_eq!(
        *activations.lock().expect("activation log poisoned"),
        [0, 1, 2]
    );
}

#[test]
fn callback_only_rebuild_is_no_change_and_realized_cells_dispatch_latest_callback() {
    let fixture = SourceFixture::new(100, 10);
    let generation = Observable::new(0_u64);
    let activations = Arc::new(Mutex::new(Vec::new()));
    let mut h =
        fixture.action_only_rebuilding_harness(generation.clone(), Arc::clone(&activations));
    h.pump();
    h.click_at(40.0, 44.0);
    let before = h.table_diagnostics();

    generation.set(1);
    h.pump();

    let after = h.table_diagnostics();
    assert_eq!(after.full_layouts, before.full_layouts);
    assert_eq!(after.full_window_resets, before.full_window_resets);
    assert_eq!(after.body_mounts, before.body_mounts);
    assert_eq!(after.body_unmounts, before.body_unmounts);
    assert_eq!(after.source_row_reads, before.source_row_reads);
    assert_eq!(after.source_cell_reads, before.source_cell_reads);
    assert_eq!(
        after.source_descriptor_reads,
        before.source_descriptor_reads
    );
    assert_eq!(after.spatial_bulk_rebuilds, before.spatial_bulk_rebuilds);

    h.click_at(40.0, 44.0);
    assert_eq!(
        *activations.lock().expect("activation log poisoned"),
        [0, 1],
    );
}

#[test]
fn custom_placeholder_factory_recreation_is_no_change_but_future_builds_use_latest_factory() {
    let fixture = SourceFixture::new(100, 10);
    fixture.set_row_state(TableIndex::ZERO, kui_table::TableLoadState::Loading);
    let generation = Observable::new(0_u64);
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut h =
        fixture.placeholder_rebuilding_harness(generation.clone(), Arc::clone(&observations));
    h.pump();
    assert!(
        observations
            .lock()
            .expect("placeholder observation log poisoned")
            .contains(&0),
    );
    let before = h.table_diagnostics();

    generation.set(1);
    h.pump();

    let after = h.table_diagnostics();
    assert_eq!(after.full_layouts, before.full_layouts);
    assert_eq!(after.full_window_resets, before.full_window_resets);
    assert_eq!(after.body_mounts, before.body_mounts);
    assert_eq!(after.body_unmounts, before.body_unmounts);
    observations
        .lock()
        .expect("placeholder observation log poisoned")
        .clear();

    fixture.publish_row_state(TableIndex::ZERO, kui_table::TableLoadState::Empty);
    h.pump();
    assert!(
        observations
            .lock()
            .expect("placeholder observation log poisoned")
            .contains(&1),
        "a later bounded source update must invoke the latest retained factory",
    );
}

#[test]
fn frozen_and_deep_scrolling_demand_stays_two_disjoint_bands() {
    let fixture = SourceFixture::new(1_000, 1_000_000);
    let mut h = fixture.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    h.set_table_position(GridPosition {
        rows: AxisPosition::START,
        columns: AxisPosition::new(TableIndex::new(900_000), 0.0).unwrap(),
    });
    h.pump();
    let demand = fixture.last_demand();
    let regions = demand.visible().regions();
    assert_eq!(regions.len(), 2);
    assert_eq!(regions[0].columns.start(), TableIndex::ZERO);
    assert_eq!(regions[0].columns.end_exclusive(), TableIndex::new(2));
    assert!(regions[1].columns.start() >= TableIndex::new(900_000));
    assert!(
        regions
            .iter()
            .map(|region| region.columns.len())
            .sum::<u64>()
            < 64
    );
}
