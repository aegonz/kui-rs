#![cfg(feature = "test-introspection")]

//! Source-first capstone for the current Symbol Coverage-shaped Table surface.
//!
//! This composes the completed source, interaction, selection, and
//! accessibility contracts in one retained tree: bounded virtualization,
//! frozen/scrolling routing,
//! source-owned sort/resize/reorder, consolidated hover, stable-key actions,
//! and native scrollbar ownership.

pub mod support;

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use kui::accessibility::AccessibilityRole;
use kui::component::AnyView;
use kui::composites::{AxisPosition, GridPosition, ScrollPhysics, ScrollbarVisibility, TableIndex};
use kui::input::MouseButton;
use kui::layout::Point;
use kui::style::{Color, Paint};
use kui_table::testing::DeterministicIntentTokens;
use kui_table::{
    CellActionContext, Table, TableColumnSource, TableDataSource, TableLoadState, TableStyle,
};

use support::TableHarnessExt;
use support::operations::OperationFixture;

const HOVER: Color = Color::rgba(0x28, 0x78, 0xb8, 0x55);

#[test]
fn source_first_symbol_coverage_capstone_stays_bounded_and_key_correct() {
    let fixture = OperationFixture::new(600, 12);
    let activations = Arc::new(Mutex::new(Vec::<CellActionContext<u64, u64>>::new()));
    let recorded = Arc::clone(&activations);
    let data: Arc<dyn TableDataSource<String, u64, u64>> = fixture.data.clone();
    let columns: Arc<dyn TableColumnSource<String, u64>> = fixture.columns.clone();
    let tokens = DeterministicIntentTokens::starting_at(NonZeroU64::new(1).unwrap());
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(520.0, 300.0)
        .build(move || {
            let recorded = Arc::clone(&recorded);
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&columns))
                    .frozen_columns(TableIndex::new(1))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Always)
                    .style(TableStyle::default().row_hover_background(HOVER))
                    .with_intent_tokens(tokens.clone())
                    .on_cell_activate(move |context| {
                        recorded
                            .lock()
                            .expect("capstone activation log poisoned")
                            .push(context);
                    }),
            ) as Box<dyn AnyView>
        });
    harness.pump_until_idle();
    let initial = harness.table_diagnostics();
    assert!(initial.realized_rows < 600);
    assert!(initial.realized_body_cells <= initial.retained_window_cell_capacity);
    assert!(initial.realized_frozen_body_cells > 0);

    // Sort is source-owned: the click records intent and only the publication
    // commits the indicator/state.
    harness.click_at(120.0, 15.0);
    assert_eq!(fixture.data.sort_requests().len(), 1);
    fixture.data.commit_last_sort();
    harness.pump_until_idle();

    // Reorder within the scrolling segment, then publish the new immutable
    // stable-key order.
    harness.mouse_down(MouseButton::Left, 200.0, 15.0);
    harness.move_mouse(100.0, 15.0);
    harness.mouse_up(MouseButton::Left, 100.0, 15.0);
    assert_eq!(fixture.columns.reorder_requests().len(), 1);
    fixture.columns.commit_last_reorder();
    harness.pump_until_idle();

    // Resize the frozen key and publish the source-owned metrics snapshot.
    harness.mouse_down(MouseButton::Left, 78.0, 15.0);
    harness.move_mouse(118.0, 15.0);
    harness.mouse_up(MouseButton::Left, 118.0, 15.0);
    assert_eq!(fixture.columns.resize_requests().len(), 1);
    fixture.columns.commit_last_resize();
    harness.pump_until_idle();
    assert_eq!(
        harness
            .query()
            .with_role(AccessibilityRole::ColumnHeader)
            .with_label("Column 0")
            .one()
            .bounds
            .expect("frozen Symbol-like header is realized")
            .width(),
        120.0,
    );

    harness.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(400), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(5), 0.0).unwrap(),
    });
    harness.pump_until_idle();
    let snapshot = fixture.columns.snapshot();
    let frozen_key = match snapshot.column_key(TableIndex::ZERO) {
        TableLoadState::Ready(key) => key,
        state => panic!("frozen capstone key must be ready, got {state:?}"),
    };
    let scrolling_key = match snapshot.column_key(TableIndex::new(5)) {
        TableLoadState::Ready(key) => key,
        state => panic!("scrolling capstone key must be ready, got {state:?}"),
    };

    harness.move_mouse(200.0, 44.0);
    let hover_quads: Vec<_> = harness
        .snapshot()
        .rects()
        .into_iter()
        .filter(|rect| rect.fill == Some(Paint::Solid(HOVER)))
        .map(kui::render::RectPrimitive::cached_aabb)
        .collect();
    assert_eq!(hover_quads.len(), 1);
    assert!(hover_quads[0].contains(Point::new(200.0, 44.0)));

    harness.click_at(40.0, 44.0);
    harness.click_at(160.0, 44.0);
    let activations = activations
        .lock()
        .expect("capstone activation log poisoned");
    assert_eq!(activations.len(), 2);
    assert_eq!(activations[0].row_key, 400);
    assert_eq!(activations[0].column_key, frozen_key);
    assert_eq!(activations[0].display_column, TableIndex::ZERO);
    assert_eq!(activations[1].row_key, 400);
    assert_eq!(activations[1].column_key, scrolling_key);
    assert_eq!(activations[1].display_column, TableIndex::new(5));
    drop(activations);

    let final_diagnostics = harness.table_diagnostics();
    assert!(final_diagnostics.realized_rows < 600);
    assert!(
        final_diagnostics.realized_body_cells <= final_diagnostics.retained_window_cell_capacity,
    );
}
