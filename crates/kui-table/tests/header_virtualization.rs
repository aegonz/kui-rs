#![cfg(feature = "test-introspection")]

pub mod support;

use std::time::Duration;

use kui::accessibility::AccessibilityRole;
use kui::composites::{AxisPosition, AxisRange, GridPosition, TableIndex};
use kui::layout::Size;
use kui::state::Observable;
use kui_table::{DemandDirection, TableViewportDemand};

use support::{SourceFixture, TableHarnessExt, TestColumnKey};

fn assert_stationary_demand(demand: &TableViewportDemand<TestColumnKey>) {
    assert_eq!(demand.row_direction(), DemandDirection::Stationary);
    assert_eq!(demand.column_direction(), DemandDirection::Stationary);
    assert_eq!(demand.row_velocity(), 0.0);
    assert_eq!(demand.column_velocity(), 0.0);
    assert_eq!(
        demand.predicted().regions(),
        demand.overscan().regions(),
        "stationary demand must not retain a speculative future window",
    );
}

fn demand_frame_items(demand: &TableViewportDemand<TestColumnKey>) -> usize {
    let mut required = 0_u128;
    for region in demand.overscan().regions() {
        required = required
            .checked_add(u128::from(region.rows.len()) * u128::from(region.columns.len()))
            .unwrap();
    }
    required = required
        .checked_add(axis_union_len(
            demand
                .predicted()
                .regions()
                .iter()
                .map(|region| region.rows),
        ))
        .and_then(|total| {
            total.checked_add(
                axis_union_len(
                    demand
                        .predicted()
                        .regions()
                        .iter()
                        .map(|region| region.columns),
                ) * 2,
            )
        })
        .unwrap();
    usize::try_from(required).expect("bounded fixture demand fits usize")
}

fn axis_union_len(ranges: impl Iterator<Item = AxisRange>) -> u128 {
    let mut ranges = ranges.collect::<Vec<_>>();
    ranges.sort_unstable_by_key(|range| range.start());
    let mut total = 0_u128;
    let mut current: Option<AxisRange> = None;
    for range in ranges {
        let Some(previous) = current else {
            current = Some(range);
            continue;
        };
        if previous.end_exclusive() >= range.start() {
            current = Some(
                AxisRange::new(
                    previous.start(),
                    previous.end_exclusive().max(range.end_exclusive()),
                )
                .unwrap(),
            );
        } else {
            total += u128::from(previous.len());
            current = Some(range);
        }
    }
    total + current.map_or(0, |range| u128::from(range.len()))
}

#[test]
fn shared_realization_budget_is_exact_fail_closed_and_recovers() {
    let probe = SourceFixture::new(10_000, 10_000);
    let mut probe_h = probe.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    let position = GridPosition {
        rows: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
    };
    probe_h.set_table_position(position);
    probe_h.pump();
    let required = demand_frame_items(&probe.last_demand());
    assert!(required > 1);

    let exact = SourceFixture::new(10_000, 10_000);
    let exact_budget = Observable::new(required);
    let mut exact_h =
        exact.budget_harness(Size::new(500.0, 240.0), TableIndex::new(2), exact_budget);
    exact_h.set_table_position(position);
    exact_h.pump();
    assert!(exact.latest_demand().is_some(), "the exact limit must pass");

    let blocked = SourceFixture::new(10_000, 10_000);
    let blocked_budget = Observable::new(required - 1);
    let mut blocked_h = blocked.budget_harness(
        Size::new(500.0, 240.0),
        TableIndex::new(2),
        blocked_budget.clone(),
    );
    blocked_h.set_table_position(position);
    blocked_h.pump();
    assert!(
        blocked.latest_demand().is_none(),
        "budget failure must suspend stale source demand",
    );
    assert_eq!(
        blocked_h
            .query()
            .with_role(AccessibilityRole::Table)
            .with_label_contains("budget allows")
            .count(),
        1,
        "one non-actionable typed budget surface must replace stale table semantics",
    );
    assert_eq!(
        blocked_h.query().with_role(AccessibilityRole::Cell).count(),
        0,
        "blocked retained cells and headers must be absent from accessibility",
    );

    blocked_h.resize(0.0, 0.0);
    blocked_budget.set(required);
    blocked_h.pump();
    assert!(
        blocked.latest_demand().is_none(),
        "a degenerate viewport adopts no authorized window and must keep source demand suspended",
    );
    assert_eq!(
        blocked_h
            .query()
            .with_role(AccessibilityRole::Table)
            .with_label_contains("budget allows")
            .count(),
        1,
        "a degenerate probe may not expose retained descendants or clear the budget boundary",
    );
    assert_eq!(
        blocked_h.query().with_role(AccessibilityRole::Cell).count(),
        0,
    );

    blocked.publish_dimensions(0, 10_000);
    blocked_h.resize(500.0, 240.0);
    blocked_h.pump();
    assert!(
        blocked.latest_demand().is_some(),
        "raising the budget must recover and republish demand",
    );
    assert!(
        blocked_h
            .query()
            .with_role(AccessibilityRole::ColumnHeader)
            .with_label("Column 0")
            .one()
            .bounds
            .is_some(),
        "a legal zero-row recovery must expose real projected headers",
    );
    assert_eq!(blocked_h.table_diagnostics().realized_body_cells, 0);
    assert_eq!(
        blocked_h
            .query()
            .with_role(AccessibilityRole::Table)
            .count(),
        1,
        "recovery must replace the fail-closed surface with normal Table semantics",
    );
    assert_eq!(
        blocked_h
            .query()
            .with_role(AccessibilityRole::Table)
            .with_label_contains("budget allows")
            .count(),
        0,
        "the fail-closed budget label must clear after recovery",
    );
}

#[test]
fn initial_budget_failure_precedes_source_reads_and_child_mounts() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let mut h = fixture.budget_harness(
        Size::new(500.0, 240.0),
        TableIndex::new(2),
        Observable::new(1),
    );
    h.pump();

    assert!(fixture.latest_demand().is_none());
    let diagnostics = h.table_diagnostics();
    assert_eq!(
        (
            diagnostics.source_row_reads,
            diagnostics.source_cell_reads,
            diagnostics.source_descriptor_reads,
        ),
        (0, 0, 0),
        "an initially over-budget frame must fail before touching source rows, cells, or descriptors",
    );
    assert_eq!(
        (diagnostics.body_mounts, diagnostics.header_mounts),
        (0, 0),
        "an initially over-budget frame must not mount body or header children",
    );
}

#[test]
fn zero_width_scrolling_segment_obeys_the_exact_shared_budget() {
    let size = Size::new(100.0, 240.0);
    let frozen = TableIndex::new(100);
    let probe = SourceFixture::new(10_000, 1_000);
    let mut probe_h = probe.frozen_harness(size, frozen);
    probe_h.pump();
    let demand = probe.last_demand();
    assert_eq!(
        demand.visible().regions().len(),
        1,
        "the frozen prefix must consume the viewport and leave no scrolling region",
    );
    let required = demand_frame_items(&demand);
    assert!(required > 1);

    let exact = SourceFixture::new(10_000, 1_000);
    let mut exact_h = exact.budget_harness(size, frozen, Observable::new(required));
    exact_h.pump();
    assert!(
        exact.latest_demand().is_some(),
        "the exact combined body, source-projection, and frozen-header cost must pass",
    );

    let blocked = SourceFixture::new(10_000, 1_000);
    let mut blocked_h = blocked.budget_harness(size, frozen, Observable::new(required - 1));
    blocked_h.pump();
    assert!(
        blocked.latest_demand().is_none(),
        "one item below the exact cost must fail even when the scrolling segment is empty",
    );
}

#[test]
fn frozen_count_rebuild_preflights_candidate_maps_at_the_exact_budget() {
    let size = Size::new(500.0, 240.0);
    let target_frozen = TableIndex::new(5);
    let probe = SourceFixture::new(10_000, 10_000);
    let mut probe_h = probe.frozen_harness(size, target_frozen);
    probe_h.pump();
    let required = demand_frame_items(&probe.last_demand());

    let fixture = SourceFixture::new(10_000, 10_000);
    let frozen = Observable::new(TableIndex::new(2));
    let budget = Observable::new(16_384);
    let mut h = fixture.dynamic_budget_frozen_harness(size, frozen.clone(), budget.clone());
    h.pump();
    assert!(fixture.latest_demand().is_some());

    budget.set(required);
    frozen.set(target_frozen);
    h.pump();
    let demand = fixture
        .latest_demand()
        .expect("candidate segment maps must be accepted at their exact cost");
    assert_eq!(
        demand.visible().regions().len(),
        1,
        "the canonical source demand must merge adjacent frozen and scrolling bands",
    );
    assert!(
        demand.visible().regions()[0]
            .columns
            .contains(TableIndex::new(4)),
        "the rebuilt frozen region must be mapped with the prospective five-column prefix",
    );
    assert!(
        demand.visible().regions()[0]
            .columns
            .contains(TableIndex::new(5)),
        "the rebuilt scrolling suffix must begin after the prospective five-column prefix",
    );
}

#[test]
fn predicted_only_work_is_charged_to_the_shared_budget() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let budget = Observable::new(16_384);
    let mut h = fixture.budget_harness(Size::new(500.0, 240.0), TableIndex::new(2), budget.clone());
    let baseline = GridPosition {
        rows: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
    };
    h.set_table_position(baseline);
    h.pump();
    let stationary_required = demand_frame_items(&fixture.last_demand());
    budget.set(stationary_required);
    h.pump();
    assert!(fixture.latest_demand().is_some());

    h.advance_time(Duration::from_millis(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(110), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(105), 0.0).unwrap(),
    });
    h.pump();
    assert!(
        fixture.latest_demand().is_none(),
        "future-only projection/header visits must not escape the shared budget",
    );
}

fn assert_directional_two_band_prediction(
    demand: &TableViewportDemand<TestColumnKey>,
    direction: DemandDirection,
) {
    let overscan = demand.overscan().regions();
    let predicted = demand.predicted().regions();
    assert_eq!(
        overscan.len(),
        2,
        "the fixture must expose two overscan bands"
    );
    assert_eq!(
        predicted.len(),
        2,
        "prediction must preserve the exact frozen-plus-scrolling union",
    );

    let overscan_frozen = &overscan[0];
    let overscan_scrolling = &overscan[1];
    let predicted_frozen = &predicted[0];
    let predicted_scrolling = &predicted[1];
    assert!(overscan_frozen.columns.contains(TableIndex::ZERO));
    assert!(predicted_frozen.columns.contains(TableIndex::ZERO));
    assert!(!overscan_scrolling.columns.contains(TableIndex::ZERO));
    assert!(!predicted_scrolling.columns.contains(TableIndex::ZERO));

    assert_eq!(predicted_frozen.rows, predicted_scrolling.rows);
    assert_eq!(overscan_frozen.rows, overscan_scrolling.rows);
    assert_eq!(
        predicted_frozen.columns, overscan_frozen.columns,
        "the frozen horizontal band must remain stationary",
    );

    match direction {
        DemandDirection::Positive => {
            assert_eq!(
                predicted_frozen.rows.start(),
                overscan_frozen.rows.start(),
                "positive row motion may not speculate behind the viewport",
            );
            assert!(
                predicted_frozen.rows.end_exclusive() > overscan_frozen.rows.end_exclusive(),
                "positive row motion must speculate ahead",
            );
            assert_eq!(
                predicted_scrolling.columns.start(),
                overscan_scrolling.columns.start(),
                "positive column motion may not speculate behind the viewport",
            );
            assert!(
                predicted_scrolling.columns.end_exclusive()
                    > overscan_scrolling.columns.end_exclusive(),
                "positive column motion must speculate ahead",
            );
        }
        DemandDirection::Negative => {
            assert!(
                predicted_frozen.rows.start() < overscan_frozen.rows.start(),
                "negative row motion must speculate ahead",
            );
            assert_eq!(
                predicted_frozen.rows.end_exclusive(),
                overscan_frozen.rows.end_exclusive(),
                "negative row motion may not speculate behind the viewport",
            );
            assert!(
                predicted_scrolling.columns.start() < overscan_scrolling.columns.start(),
                "negative column motion must speculate ahead",
            );
            assert_eq!(
                predicted_scrolling.columns.end_exclusive(),
                overscan_scrolling.columns.end_exclusive(),
                "negative column motion may not speculate behind the viewport",
            );
        }
        DemandDirection::Stationary => panic!("directional assertion requires motion"),
    }
}

#[test]
fn demand_prediction_tracks_signed_motion_on_both_axes_and_stops_exactly() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let mut h = fixture.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    let baseline = GridPosition {
        rows: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
    };
    h.set_table_position(baseline);
    h.pump();
    assert_stationary_demand(&fixture.last_demand());

    h.advance_time(Duration::from_millis(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(110), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(105), 0.0).unwrap(),
    });
    h.pump();
    let positive = fixture.last_demand();
    assert_eq!(positive.row_direction(), DemandDirection::Positive);
    assert_eq!(positive.column_direction(), DemandDirection::Positive);
    assert!((positive.row_velocity() - 2_800.0).abs() < 1e-9);
    assert!((positive.column_velocity() - 4_000.0).abs() < 1e-9);
    assert_directional_two_band_prediction(&positive, DemandDirection::Positive);

    h.advance_time(Duration::from_millis(100));
    h.set_table_position(baseline);
    h.pump();
    let negative = fixture.last_demand();
    assert_eq!(negative.row_direction(), DemandDirection::Negative);
    assert_eq!(negative.column_direction(), DemandDirection::Negative);
    assert!((negative.row_velocity() + 2_800.0).abs() < 1e-9);
    assert!((negative.column_velocity() + 4_000.0).abs() < 1e-9);
    assert_directional_two_band_prediction(&negative, DemandDirection::Negative);

    h.advance_time(Duration::from_millis(100));
    h.set_table_position(baseline);
    h.pump();
    assert_stationary_demand(&fixture.last_demand());

    h.advance_time(Duration::from_millis(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(101), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(101), 0.0).unwrap(),
    });
    h.pump();
    assert_stationary_demand(&fixture.last_demand());

    h.advance_time(Duration::from_millis(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(102), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(102), 0.0).unwrap(),
    });
    h.pump();
    let restarted = fixture.last_demand();
    assert_eq!(restarted.row_direction(), DemandDirection::Positive);
    assert_eq!(restarted.column_direction(), DemandDirection::Positive);
}

#[test]
fn schema_and_degenerate_viewports_reset_motion_history() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let mut h = fixture.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(100), 0.0).unwrap(),
    });
    h.pump();

    h.advance_time(Duration::from_millis(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(110), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(105), 0.0).unwrap(),
    });
    h.pump();
    assert_eq!(
        fixture.last_demand().row_direction(),
        DemandDirection::Positive,
    );

    fixture.publish_column_schema();
    h.advance_time(Duration::from_millis(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(120), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(110), 0.0).unwrap(),
    });
    h.pump();
    assert_stationary_demand(&fixture.last_demand());

    h.resize(0.0, 0.0);
    h.advance_time(Duration::from_millis(100));
    h.pump();
    assert_stationary_demand(&fixture.last_demand());

    h.resize(500.0, 240.0);
    h.advance_time(Duration::from_millis(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(130), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(115), 0.0).unwrap(),
    });
    h.pump();
    assert_stationary_demand(&fixture.last_demand());
}

#[test]
fn frozen_prefix_consumes_available_width_before_the_scrolling_suffix() {
    let fixture = SourceFixture::new(1_000, 1_000);
    let mut h = fixture.frozen_harness(Size::new(100.0, 240.0), TableIndex::new(100));
    h.set_table_position(GridPosition {
        rows: AxisPosition::START,
        columns: AxisPosition::new(TableIndex::new(900), 0.0).unwrap(),
    });
    h.pump();

    let demand = fixture.last_demand();
    let regions = demand.visible().regions();
    assert_eq!(
        regions.len(),
        1,
        "a frozen prefix wider than the viewport leaves no visible scrolling band"
    );
    assert_eq!(regions[0].columns.start(), TableIndex::ZERO);
    assert!(
        regions[0].columns.len() <= 2,
        "the clipped frozen viewport may demand only the visible prefix"
    );
}

#[test]
fn billion_scale_headers_and_both_body_segments_stay_viewport_bounded() {
    let fixture = SourceFixture::new(1_000_000_000, 1_000_000_000);
    let mut h = fixture.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    h.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(900_000_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(900_000_000), 0.0).unwrap(),
    });
    h.pump();
    let diagnostics = h.table_diagnostics();

    assert!(diagnostics.realized_header_cells > 0);
    assert!(diagnostics.realized_frozen_headers > 0);
    assert!(diagnostics.realized_frozen_body_cells > 0);
    assert!(diagnostics.realized_header_cells <= 32);
    assert!(diagnostics.realized_frozen_headers <= 4);
    assert!(diagnostics.realized_frozen_body_cells <= diagnostics.realized_body_cells);
    assert!(diagnostics.source_descriptor_reads <= 64);
}

#[test]
fn headers_reuse_the_exact_bounded_table_projection_without_source_rereads() {
    let fixture = SourceFixture::new(1_000_000, 1_000_000);
    let mut h = fixture.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    h.pump();
    let projected = fixture.last_demand().predicted().regions().to_vec();
    let projected_columns: u64 = projected.iter().map(|region| region.columns.len()).sum();
    let reads = h.table_diagnostics().source_descriptor_reads;
    assert_eq!(
        reads,
        projected_columns * 2,
        "one key + descriptor read per projected column"
    );

    h.resize(499.0, 240.0);
    h.pump();
    assert_eq!(
        fixture.last_demand().predicted().regions(),
        projected.as_slice()
    );
    assert_eq!(
        h.table_diagnostics().source_descriptor_reads,
        reads,
        "an unchanged projection is reused by both retained headers",
    );
}

#[test]
fn degenerate_header_probe_preserves_retained_nodes_and_pending_topology() {
    let fixture = SourceFixture::new(1_000, 1_000);
    let mut h = fixture.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    h.pump();
    let before = h.table_diagnostics();
    assert!(before.realized_header_cells > 0);

    h.resize(0.0, 240.0);
    h.pump();
    let degenerate = h.table_diagnostics();
    assert_eq!(degenerate.header_mounts, before.header_mounts);
    assert_eq!(degenerate.header_unmounts, before.header_unmounts);

    fixture.publish_dimensions(1_000, 1_200);
    h.pump();
    let pending = h.table_diagnostics();
    assert_eq!(pending.header_mounts, before.header_mounts);
    assert_eq!(pending.header_unmounts, before.header_unmounts);

    h.resize(500.0, 240.0);
    h.pump();
    let restored = h.table_diagnostics();
    assert!(restored.header_mounts > before.header_mounts);
    assert!(restored.header_unmounts > before.header_unmounts);
    assert_eq!(restored.realized_header_cells, before.realized_header_cells);

    h.set_table_position(GridPosition {
        rows: AxisPosition::START,
        columns: AxisPosition::new(TableIndex::new(1_100), 0.0).unwrap(),
    });
    h.pump();
    assert_eq!(h.table_position().columns.leading(), TableIndex::new(1_100));
    assert!(
        fixture
            .last_demand()
            .visible()
            .regions()
            .iter()
            .any(|region| region.columns.contains(TableIndex::new(1_100))),
        "topology published while the viewport was degenerate must be applied when geometry returns",
    );
}

#[test]
fn public_table_positions_remain_global_across_the_frozen_split() {
    let fixture = SourceFixture::new(100, 1_000);
    let mut h = fixture.frozen_harness(Size::new(500.0, 240.0), TableIndex::new(2));
    h.pump();

    h.set_table_position(GridPosition::START);
    assert_eq!(
        h.table_position().columns.leading(),
        TableIndex::new(2),
        "a frozen-prefix request clamps to the scrolling segment's global start",
    );
    h.set_table_position(GridPosition {
        rows: AxisPosition::START,
        columns: AxisPosition::new(TableIndex::new(900), 0.0).unwrap(),
    });
    assert_eq!(h.table_position().columns.leading(), TableIndex::new(900),);
}
