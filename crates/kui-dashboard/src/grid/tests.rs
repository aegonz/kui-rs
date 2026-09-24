use super::*;
use kui::animation::Transaction;
use kui::component::primitives::Empty;
use kui::environment::Environment;
use kui::layout::LayoutOwner;

/// Helper to create a test GridElement with default values.
fn test_grid_element(
    columns: Vec<GridTrack>,
    rows: Vec<GridTrack>,
    spacing: f32,
    column_sizes: Vec<f32>,
    row_sizes: Vec<f32>,
    bounds: Rect,
    interactive: bool,
) -> GridElement {
    GridElement {
        id: kui::interaction::ElementId::new(),
        children: vec![],
        placements: vec![],
        child_bounds_cache: vec![],
        columns,
        rows,
        spacing,
        column_sizes,
        row_sizes,
        last_available: Size::ZERO,
        bounds,
        drag_state: None,
        drag_preview: DragPreview::default(),
        interactive,
        needs_layout: false,
        retained: RetainedRemovals::default(),
        dirty: DirtyFlags::default(),
    }
}

/// Helper to create a GridElement with a single child for testing.
#[allow(clippy::too_many_arguments)]
fn test_grid_element_with_child(
    columns: Vec<GridTrack>,
    rows: Vec<GridTrack>,
    spacing: f32,
    column_sizes: Vec<f32>,
    row_sizes: Vec<f32>,
    bounds: Rect,
    interactive: bool,
    child: ElementNode,
    placement: GridPlacement,
    child_bounds: Rect,
) -> GridElement {
    GridElement {
        id: kui::interaction::ElementId::new(),
        children: vec![child],
        placements: vec![placement],
        child_bounds_cache: vec![child_bounds],
        columns,
        rows,
        spacing,
        column_sizes,
        row_sizes,
        last_available: Size::new(bounds.width(), bounds.height()),
        bounds,
        drag_state: None,
        drag_preview: DragPreview::default(),
        interactive,
        needs_layout: false,
        retained: RetainedRemovals::default(),
        dirty: DirtyFlags::default(),
    }
}

#[test]
fn test_grid_track_fixed() {
    let track = GridTrack::fixed(100.0);
    assert!(matches!(track.size, GridTrackSize::Fixed(100.0)));
}

#[test]
fn test_grid_track_fraction() {
    let track = GridTrack::fraction(2.0);
    assert!(matches!(track.size, GridTrackSize::Fraction(2.0)));
}

#[test]
fn test_grid_track_auto() {
    let track = GridTrack::auto();
    assert!(matches!(track.size, GridTrackSize::Auto));
}

#[test]
fn test_grid_track_constraints() {
    let track = GridTrack::fraction(1.0).min_size(50.0).max_size(200.0);
    assert_eq!(track.min, Some(50.0));
    assert_eq!(track.max, Some(200.0));
}

#[test]
fn test_grid_placement_single_cell() {
    let placement = GridPlacement::cell(2, 3);
    assert_eq!(placement.column, 2..3);
    assert_eq!(placement.row, 3..4);
    assert!(!placement.spans_columns());
    assert!(!placement.spans_rows());
}

#[test]
fn test_grid_placement_spanning() {
    let placement = GridPlacement::new(0..2, 1..3);
    assert!(placement.spans_columns());
    assert!(placement.spans_rows());
}

#[test]
fn test_grid_cell_build() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let cell = GridCell::new(Empty, 0..1, 0..1);
    let element = cell.build(&mut ctx);

    assert_eq!(element.placement.column, 0..1);
    assert_eq!(element.placement.row, 0..1);
}

#[test]
fn test_grid_cell_at() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let cell = GridCell::at(Empty, 2, 3);
    let element = cell.build(&mut ctx);

    assert_eq!(element.placement.column, 2..3);
    assert_eq!(element.placement.row, 3..4);
}

#[test]
fn test_grid_element_initial_track_sizes_fixed() {
    let element = test_grid_element(
        vec![GridTrack::fixed(100.0), GridTrack::fixed(200.0)],
        vec![],
        0.0,
        vec![],
        vec![],
        Rect::ZERO,
        false,
    );

    let sizes = element.initial_track_sizes(&element.columns, 500.0, &[]);
    assert_eq!(sizes, vec![100.0, 200.0]);
}

#[test]
fn test_grid_element_initial_track_sizes_fraction() {
    let element = test_grid_element(
        vec![GridTrack::fraction(1.0), GridTrack::fraction(2.0)],
        vec![],
        0.0,
        vec![],
        vec![],
        Rect::ZERO,
        false,
    );

    let sizes = element.initial_track_sizes(&element.columns, 300.0, &[]);
    assert_eq!(sizes, vec![100.0, 200.0]);
}

#[test]
fn test_grid_element_initial_track_sizes_mixed() {
    let element = test_grid_element(
        vec![
            GridTrack::fixed(100.0),
            GridTrack::fraction(1.0),
            GridTrack::fraction(1.0),
        ],
        vec![],
        0.0,
        vec![],
        vec![],
        Rect::ZERO,
        false,
    );

    let sizes = element.initial_track_sizes(&element.columns, 400.0, &[]);
    // Fixed: 100, remaining 300 split between 2 fractions
    assert_eq!(sizes, vec![100.0, 150.0, 150.0]);
}

#[test]
fn test_grid_element_track_with_spacing() {
    let element = test_grid_element(
        vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
        vec![],
        10.0,
        vec![],
        vec![],
        Rect::ZERO,
        false,
    );

    let sizes = element.resolve_tracks_with_spans(&element.columns, 210.0, &[], &[]);
    // 210 - 10 (spacing) = 200, split evenly
    assert_eq!(sizes, vec![100.0, 100.0]);
}

#[test]
fn test_grid_element_track_min_constraint() {
    let element = test_grid_element(
        vec![
            GridTrack::fraction(1.0).min_size(150.0),
            GridTrack::fraction(1.0),
        ],
        vec![],
        0.0,
        vec![],
        vec![],
        Rect::ZERO,
        false,
    );

    let sizes = element.resolve_tracks_with_spans(&element.columns, 200.0, &[], &[]);
    // First track should be clamped to min 150
    assert_eq!(sizes[0], 150.0);
    assert_eq!(sizes[1], 100.0);
}

#[test]
fn test_grid_element_track_max_constraint() {
    let element = test_grid_element(
        vec![
            GridTrack::fraction(1.0).max_size(50.0),
            GridTrack::fraction(1.0),
        ],
        vec![],
        0.0,
        vec![],
        vec![],
        Rect::ZERO,
        false,
    );

    let sizes = element.resolve_tracks_with_spans(&element.columns, 200.0, &[], &[]);
    // First track should be clamped to max 50
    assert_eq!(sizes[0], 50.0);
    assert_eq!(sizes[1], 100.0);
}

#[test]
fn test_grid_element_column_offset() {
    let element = test_grid_element(
        vec![],
        vec![],
        10.0,
        vec![100.0, 150.0, 200.0],
        vec![],
        Rect::ZERO,
        false,
    );

    assert_eq!(element.column_offset(0), 0.0);
    assert_eq!(element.column_offset(1), 110.0); // 100 + 10 spacing
    assert_eq!(element.column_offset(2), 270.0); // 100 + 150 + 20 spacing
}

#[test]
fn test_grid_element_column_span_size() {
    let element = test_grid_element(
        vec![],
        vec![],
        10.0,
        vec![100.0, 150.0, 200.0],
        vec![],
        Rect::ZERO,
        false,
    );

    // Single column
    assert_eq!(element.column_span_size(&(0..1)), 100.0);
    // Two columns + spacing
    assert_eq!(element.column_span_size(&(0..2)), 260.0); // 100 + 150 + 10
    // Three columns + spacing
    assert_eq!(element.column_span_size(&(0..3)), 470.0); // 100 + 150 + 200 + 20
}

#[test]
fn test_grid_element_row_span_size() {
    let element = test_grid_element(
        vec![],
        vec![],
        12.0,
        vec![],
        vec![40.0, 60.0, 80.0],
        Rect::ZERO,
        false,
    );

    assert_eq!(element.row_span_size(&(0..1)), 40.0);
    assert_eq!(element.row_span_size(&(0..2)), 112.0);
    assert_eq!(element.row_span_size(&(1..3)), 152.0);
    assert_eq!(element.row_span_size(&(0..3)), 204.0);
}

#[test]
fn test_grid_layout() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let cell = GridCell::at(Empty, 0, 0);
    let grid = Grid::new(
        vec![GridTrack::fixed(100.0), GridTrack::fixed(200.0)],
        vec![GridTrack::fixed(50.0)],
        cell,
    );

    let mut element = grid.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 100.0)),
        &mut layout_ctx,
    );

    assert_eq!(size.width, 400.0);
    assert_eq!(size.height, 100.0);
    assert_eq!(element.column_sizes, vec![100.0, 200.0]);
    assert_eq!(element.row_sizes, vec![50.0]);
}

#[test]
fn test_grid_layout_with_vec_children() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let cells = vec![GridCell::at(Empty, 0, 0), GridCell::at(Empty, 1, 0)];
    let grid = Grid::new(
        vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
        vec![GridTrack::fixed(100.0)],
        DynGridCells(cells),
    );

    let mut element = grid.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 100.0)),
        &mut layout_ctx,
    );

    assert_eq!(element.children.len(), 2);
    assert_eq!(element.column_sizes, vec![100.0, 100.0]);
}

#[test]
fn test_grid_child_bounds() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let cell = GridCell::new(Empty, 1..2, 0..1);
    let grid = Grid::new(
        vec![GridTrack::fixed(100.0), GridTrack::fixed(200.0)],
        vec![GridTrack::fixed(50.0)],
        cell,
    )
    .spacing(10.0);

    let mut element = grid.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 100.0)),
        &mut layout_ctx,
    );

    let bounds = element.compute_child_bounds(&element.placements[0]);
    assert_eq!(bounds.origin.x, 110.0); // 100 + 10 spacing
    assert_eq!(bounds.origin.y, 0.0);
    assert_eq!(bounds.width(), 200.0);
    assert_eq!(bounds.height(), 50.0);
}

#[test]
fn test_grid_spanning_child_bounds() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Child spans columns 0-2, row 0
    let cell = GridCell::new(Empty, 0..2, 0..1);
    let grid = Grid::new(
        vec![GridTrack::fixed(100.0), GridTrack::fixed(200.0)],
        vec![GridTrack::fixed(50.0)],
        cell,
    )
    .spacing(10.0);

    let mut element = grid.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 100.0)),
        &mut layout_ctx,
    );

    let bounds = element.compute_child_bounds(&element.placements[0]);
    assert_eq!(bounds.origin.x, 0.0);
    assert_eq!(bounds.origin.y, 0.0);
    // Width = 100 + 200 + 10 (spacing between)
    assert_eq!(bounds.width(), 310.0);
    assert_eq!(bounds.height(), 50.0);
}

// ========================================================================
// Grid Interaction Tests
// ========================================================================

#[test]
fn test_hit_test_empty_grid() {
    let element = test_grid_element(
        vec![GridTrack::fixed(100.0)],
        vec![GridTrack::fixed(100.0)],
        0.0,
        vec![100.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
        true,
    );

    // Hit inside bounds -> empty cell
    let result = element.hit_test(Point::new(50.0, 50.0));
    assert!(matches!(result, GridHitResult::Empty { column: 0, row: 0 }));

    // Hit outside bounds -> None
    let result = element.hit_test(Point::new(150.0, 50.0));
    assert!(matches!(result, GridHitResult::None));
}

#[test]
fn test_hit_test_column_divider() {
    let element = test_grid_element(
        vec![GridTrack::fixed(100.0), GridTrack::fixed(100.0)],
        vec![GridTrack::fixed(100.0)],
        10.0,
        vec![100.0, 100.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 210.0, 100.0),
        true,
    );

    // Hit at divider center (100 + 5 = 105)
    let result = element.hit_test(Point::new(105.0, 50.0));
    assert!(matches!(result, GridHitResult::ColumnDivider { index: 0 }));
}

#[test]
fn test_hit_test_row_divider() {
    let element = test_grid_element(
        vec![GridTrack::fixed(100.0)],
        vec![GridTrack::fixed(100.0), GridTrack::fixed(100.0)],
        10.0,
        vec![100.0],
        vec![100.0, 100.0],
        Rect::from_xywh(0.0, 0.0, 100.0, 210.0),
        true,
    );

    // Hit at row divider center (100 + 5 = 105)
    let result = element.hit_test(Point::new(50.0, 105.0));
    assert!(matches!(result, GridHitResult::RowDivider { index: 0 }));
}

#[test]
fn test_hit_test_widget_content() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let cell = GridCell::at(Empty, 0, 0);
    let child = cell.build(&mut ctx);
    let child_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

    let element = test_grid_element_with_child(
        vec![GridTrack::fixed(100.0)],
        vec![GridTrack::fixed(100.0)],
        0.0,
        vec![100.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
        true,
        ElementNode::new(child),
        GridPlacement::cell(0, 0),
        child_bounds,
    );

    // Hit center of widget (inside content, outside handle area)
    let result = element.hit_test(Point::new(50.0, 50.0));
    assert!(matches!(result, GridHitResult::Widget { index: 0, .. }));
}

#[test]
fn test_hit_test_widget_content_includes_edges() {
    // Widget resize handles are now handled by GridItem directly (SE handle only).
    // Grid's hit_test returns Widget for all positions within widget bounds.
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let cell = GridCell::at(Empty, 0, 0);
    let child = cell.build(&mut ctx);
    let child_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

    let element = test_grid_element_with_child(
        vec![GridTrack::fixed(100.0)],
        vec![GridTrack::fixed(100.0)],
        0.0,
        vec![100.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
        true,
        ElementNode::new(child),
        GridPlacement::cell(0, 0),
        child_bounds,
    );

    // Hit top-left corner - now returns Widget (GridItem handles resize internally)
    let result = element.hit_test(Point::new(2.0, 2.0));
    assert!(matches!(result, GridHitResult::Widget { index: 0, .. }));

    // Hit right edge - also returns Widget
    let result = element.hit_test(Point::new(98.0, 50.0));
    assert!(matches!(result, GridHitResult::Widget { index: 0, .. }));
}

#[test]
fn test_drag_preview_isolation() {
    let mut element = test_grid_element(
        vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
        vec![GridTrack::fixed(100.0)],
        10.0,
        vec![100.0, 100.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 210.0, 100.0),
        true,
    );

    // Start column drag
    element.start_column_drag(0, 105.0);
    assert!(element.drag_state.is_some());

    // Simulate drag move
    element.handle_drag_move(155.0, 50.0); // Move 50px right

    // Preview should be updated, but actual sizes unchanged
    assert!(element.drag_preview.column_sizes.is_some());
    assert_eq!(element.column_sizes, vec![100.0, 100.0]); // Still original
}

#[test]
fn test_drag_finalize_applies_preview() {
    let mut element = test_grid_element(
        vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
        vec![GridTrack::fixed(100.0)],
        10.0,
        vec![100.0, 100.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 210.0, 100.0),
        true,
    );

    // Start column drag at divider position
    element.start_column_drag(0, 105.0);

    // Simulate drag move
    element.handle_drag_move(155.0, 50.0); // Move 50px right

    // Finalize
    element.finalize_drag();

    // Actual sizes should now reflect the drag
    assert!(element.drag_state.is_none());
    assert!(element.drag_preview.column_sizes.is_none());
    // First column increased, second decreased
    assert!(element.column_sizes[0] > 100.0);
    assert!(element.column_sizes[1] < 100.0);
}

#[test]
fn test_drag_cancel_discards_preview() {
    let mut element = test_grid_element(
        vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
        vec![GridTrack::fixed(100.0)],
        10.0,
        vec![100.0, 100.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 210.0, 100.0),
        true,
    );

    // Start column drag
    element.start_column_drag(0, 105.0);

    // Simulate drag move
    element.handle_drag_move(155.0, 50.0);

    // Cancel instead of finalize
    element.cancel_drag();

    // State should be reset, original sizes preserved
    assert!(element.drag_state.is_none());
    assert!(element.drag_preview.column_sizes.is_none());
    assert_eq!(element.column_sizes, vec![100.0, 100.0]);
}

#[test]
fn test_column_resize_respects_min_size() {
    let element = test_grid_element(
        vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
        vec![GridTrack::fixed(100.0)],
        0.0,
        vec![50.0, 50.0],
        vec![100.0],
        Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
        true,
    );

    let mut sizes = vec![50.0, 50.0];
    // Try to resize first column to near zero
    element.apply_column_resize(&mut sizes, 0, -40.0);

    // Should be clamped to MIN_TRACK_SIZE
    assert!(sizes[0] >= GridElement::MIN_TRACK_SIZE);
    assert!(sizes[1] <= 80.0); // Can't take more than is given
}

#[test]
fn test_row_resize() {
    let mut element = test_grid_element(
        vec![GridTrack::fixed(100.0)],
        vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
        10.0,
        vec![100.0],
        vec![100.0, 100.0],
        Rect::from_xywh(0.0, 0.0, 100.0, 210.0),
        true,
    );

    // Start row drag
    element.start_row_drag(0, 105.0);
    assert!(element.drag_state.is_some());

    // Simulate drag move down
    element.handle_drag_move(50.0, 155.0);

    // Preview should be set
    assert!(element.drag_preview.row_sizes.is_some());

    // Finalize
    element.finalize_drag();
    assert!(element.row_sizes[0] > 100.0);
    assert!(element.row_sizes[1] < 100.0);
}

// Note: test_widget_resize_right_edge was removed because Grid no longer
// handles widget resize. Widget resize is now handled by GridItem directly
// via its SE resize handle (single source of truth).

#[test]
fn test_resize_edge_variants() {
    // Test all ResizeEdge variants can be created and compared
    let edges = [
        ResizeEdge::Left,
        ResizeEdge::Right,
        ResizeEdge::Top,
        ResizeEdge::Bottom,
        ResizeEdge::TopLeft,
        ResizeEdge::TopRight,
        ResizeEdge::BottomLeft,
        ResizeEdge::BottomRight,
    ];

    assert_eq!(edges.len(), 8);
    assert_ne!(ResizeEdge::Left, ResizeEdge::Right);
}

#[test]
fn test_grid_hit_result_variants() {
    // Test all GridHitResult variants
    let _widget = GridHitResult::Widget {
        index: 0,
        local_pos: Point::new(10.0, 10.0),
    };
    let _handle = GridHitResult::WidgetResizeHandle {
        index: 0,
        edge: ResizeEdge::Left,
    };
    let _col_div = GridHitResult::ColumnDivider { index: 0 };
    let _row_div = GridHitResult::RowDivider { index: 0 };
    let _empty = GridHitResult::Empty { column: 0, row: 0 };
    let _none = GridHitResult::None;
}

// ============================================================================
// Audit J7a: out-of-range placements must clamp, not panic.
// ============================================================================

/// A `GridCell::at(view, 5, 0)` on a 2-column grid used to panic inside
/// `column_offset` (slice past `column_sizes.len()`). The offset must
/// clamp to the end of the track list instead.
#[test]
fn out_of_range_placement_clamps_instead_of_panicking() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Column 5 on a 2-column grid.
    let cell = GridCell::at(Empty, 5, 0);
    let grid = Grid::new(
        vec![GridTrack::fixed(100.0), GridTrack::fixed(200.0)],
        vec![GridTrack::fixed(50.0)],
        cell,
    );

    let mut element = grid.build(&mut build_ctx);
    // This layout pass used to panic: `compute_child_bounds` sliced
    // `column_sizes[..5]` with only 2 entries.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 100.0)),
        &mut layout_ctx,
    );

    let bounds = element.compute_child_bounds(&element.placements[0]);
    // Offset clamps to the end of the real tracks: 100 + 200.
    assert_eq!(bounds.origin.x, 300.0);
    // The span lies entirely past the tracks: zero width.
    assert_eq!(bounds.width(), 0.0);
}

/// Same clamp for rows.
#[test]
fn out_of_range_row_placement_clamps_instead_of_panicking() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let cell = GridCell::at(Empty, 0, 7);
    let grid = Grid::new(
        vec![GridTrack::fixed(100.0)],
        vec![GridTrack::fixed(50.0), GridTrack::fixed(60.0)],
        cell,
    );

    let mut element = grid.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 110.0)),
        &mut layout_ctx,
    );

    let bounds = element.compute_child_bounds(&element.placements[0]);
    assert_eq!(bounds.origin.y, 110.0);
    assert_eq!(bounds.height(), 0.0);
}

// ============================================================================
// Audit J7d: `Grid<DynGridCells>` rebuild must reconcile positionally.
// ============================================================================

/// A same-shape rebuild must keep the existing cell elements (and with
/// them all element state) instead of drain-rebuilding every child.
#[test]
fn dyn_cells_same_shape_rebuild_preserves_child_identity() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let make_grid = || {
        Grid::new(
            vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
            vec![GridTrack::fixed(100.0)],
            DynGridCells(vec![GridCell::at(Empty, 0, 0), GridCell::at(Empty, 1, 0)]),
        )
    };

    let mut element = make_grid().build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 100.0)),
        &mut layout_ctx,
    );
    assert!(!element.needs_layout, "layout pass clears the flag");

    let ids_before: Vec<_> = element
        .children
        .iter()
        .map(|c| c.as_element().element_id())
        .collect();

    let changed = make_grid().rebuild(&mut element, &mut build_ctx);

    let ids_after: Vec<_> = element
        .children
        .iter()
        .map(|c| c.as_element().element_id())
        .collect();
    assert_eq!(
        ids_before, ids_after,
        "same-shape rebuild must reconcile cells in place, not drain-rebuild"
    );
    assert!(
        !element.needs_layout,
        "unchanged placements + count must not invalidate layout"
    );
    let _ = changed;
}

/// Moving a cell (placement change) must invalidate layout while still
/// preserving the cell element itself.
#[test]
fn dyn_cells_rebuild_with_moved_placement_invalidates_layout_only() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let grid_with = |second_col: usize| {
        Grid::new(
            vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
            vec![GridTrack::fixed(100.0)],
            DynGridCells(vec![
                GridCell::at(Empty, 0, 0),
                GridCell::at(Empty, second_col, 0),
            ]),
        )
    };

    let mut element = grid_with(1).build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 100.0)),
        &mut layout_ctx,
    );
    assert!(!element.needs_layout);

    let ids_before: Vec<_> = element
        .children
        .iter()
        .map(|c| c.as_element().element_id())
        .collect();

    // Mirror the production dispatch step: the reconciler marks dirty
    // elements `needs_rebuild` before invoking rebuild (see the
    // reactive_scope test notes); direct `rebuild` calls do it manually
    // so the cells' reconcile is not dirty-skipped.
    for child in &mut element.children {
        if let Some(flags) = child.as_element_mut().dirty_flags_mut() {
            flags.mark_rebuild();
        }
    }

    let changed = grid_with(0).rebuild(&mut element, &mut build_ctx);

    assert!(changed, "placement move must report change");
    assert!(
        element.needs_layout,
        "placement move must invalidate layout"
    );
    assert_eq!(
        element.placements[1].column.start, 0,
        "reconciled placement must land in the grid's placement table"
    );
    let ids_after: Vec<_> = element
        .children
        .iter()
        .map(|c| c.as_element().element_id())
        .collect();
    assert_eq!(ids_before, ids_after, "moved cell keeps its element");
}

/// Adding / removing cells (count change) must invalidate layout.
#[test]
fn dyn_cells_rebuild_with_count_change_invalidates_layout() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let grid_with = |cells: Vec<GridCell<Empty>>| {
        Grid::new(
            vec![GridTrack::fraction(1.0), GridTrack::fraction(1.0)],
            vec![GridTrack::fixed(100.0)],
            DynGridCells(cells),
        )
    };

    let mut element =
        grid_with(vec![GridCell::at(Empty, 0, 0), GridCell::at(Empty, 1, 0)]).build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 100.0)),
        &mut layout_ctx,
    );
    assert!(!element.needs_layout);

    let changed = grid_with(vec![GridCell::at(Empty, 0, 0)]).rebuild(&mut element, &mut build_ctx);

    assert!(changed);
    assert!(element.needs_layout, "count change must invalidate layout");
    assert_eq!(element.children.len(), 1);
    assert_eq!(element.placements.len(), 1);
    assert_eq!(element.child_bounds_cache.len(), 1);
}
