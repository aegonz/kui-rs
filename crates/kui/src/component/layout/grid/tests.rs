use super::*;
use crate::animation::Transaction;
use crate::component::LayoutCtx;
use crate::component::primitives::RectView;
use crate::environment::Environment;
use crate::layout::LayoutOwner;
use crate::style::Color;

fn approx(a: f32, b: f32) {
    assert!(
        (a - b).abs() < 0.01,
        "expected {a} ≈ {b} (diff = {})",
        (a - b).abs()
    );
}

// ============================================================================
// resolve_tracks
// ============================================================================

#[test]
fn resolve_tracks_fixed_only() {
    let sizes = resolve_tracks(
        &[Track::Fixed(80.0), Track::Fixed(120.0)],
        &[0.0, 0.0],
        Some(400.0),
    );
    assert_eq!(sizes, vec![80.0, 120.0]);
}

#[test]
fn resolve_tracks_fr_equal_split() {
    // Two equal-weight fr tracks split 300 between them: 150 each.
    let sizes = resolve_tracks(&[Track::Fr(1.0), Track::Fr(1.0)], &[0.0, 0.0], Some(300.0));
    approx(sizes[0], 150.0);
    approx(sizes[1], 150.0);
}

#[test]
fn resolve_tracks_fr_weighted_split() {
    // Fr(1) + Fr(2) split 300: 100 / 200.
    let sizes = resolve_tracks(&[Track::Fr(1.0), Track::Fr(2.0)], &[0.0, 0.0], Some(300.0));
    approx(sizes[0], 100.0);
    approx(sizes[1], 200.0);
}

#[test]
fn resolve_tracks_fixed_plus_fr() {
    // Fixed(80) consumes 80; leftover 220 to one Fr(1) = 220.
    let sizes = resolve_tracks(
        &[Track::Fixed(80.0), Track::Fr(1.0)],
        &[0.0, 0.0],
        Some(300.0),
    );
    approx(sizes[0], 80.0);
    approx(sizes[1], 220.0);
}

#[test]
fn resolve_tracks_auto_uses_intrinsic() {
    // Auto track takes its intrinsic; Fr takes leftover.
    let sizes = resolve_tracks(&[Track::Auto, Track::Fr(1.0)], &[60.0, 0.0], Some(200.0));
    approx(sizes[0], 60.0);
    approx(sizes[1], 140.0);
}

#[test]
fn resolve_tracks_fr_with_no_available_returns_zero() {
    // Unconstrained measure → Fr tracks fall back to zero.
    let sizes = resolve_tracks(&[Track::Fixed(50.0), Track::Fr(1.0)], &[0.0, 0.0], None);
    approx(sizes[0], 50.0);
    approx(sizes[1], 0.0);
}

#[test]
fn resolve_tracks_overflow_fixed_does_not_clamp() {
    // Fixed tracks exceed available; we still report them — overflow is the
    // caller's responsibility (recorded via the overflow sink in Grid::layout).
    let sizes = resolve_tracks(
        &[Track::Fixed(200.0), Track::Fixed(200.0)],
        &[0.0, 0.0],
        Some(100.0),
    );
    approx(sizes[0], 200.0);
    approx(sizes[1], 200.0);
}

#[test]
fn resolve_tracks_fr_zero_weight() {
    // Fr(0) participates but receives no leftover.
    let sizes = resolve_tracks(&[Track::Fr(0.0), Track::Fr(1.0)], &[0.0, 0.0], Some(100.0));
    approx(sizes[0], 0.0);
    approx(sizes[1], 100.0);
}

#[test]
fn resolve_tracks_negative_fixed_clamps_to_zero() {
    // Defensive: negative fixed sizes are clamped to 0.
    let sizes = resolve_tracks(
        &[Track::Fixed(-20.0), Track::Fr(1.0)],
        &[0.0, 0.0],
        Some(100.0),
    );
    approx(sizes[0], 0.0);
    approx(sizes[1], 100.0);
}

#[test]
fn resolve_tracks_empty_returns_empty() {
    let sizes = resolve_tracks(&[], &[], Some(100.0));
    assert!(sizes.is_empty());
}

// ============================================================================
// cumulative_offsets & span_size
// ============================================================================

#[test]
fn cumulative_offsets_with_gap() {
    let offsets = cumulative_offsets(&[100.0, 50.0, 25.0], 10.0);
    assert_eq!(offsets, vec![0.0, 110.0, 170.0, 195.0]);
}

#[test]
fn cumulative_offsets_no_gap() {
    let offsets = cumulative_offsets(&[10.0, 20.0, 30.0], 0.0);
    assert_eq!(offsets, vec![0.0, 10.0, 30.0, 60.0]);
}

#[test]
fn span_size_basic() {
    // tracks [50, 60, 70], gap 10, span tracks[0..2] = 50 + 10 + 60 = 120.
    let s = span_size(&[50.0, 60.0, 70.0], 0, 2, 10.0);
    approx(s, 120.0);
}

#[test]
fn span_size_single_track_no_gap() {
    let s = span_size(&[50.0, 60.0, 70.0], 1, 1, 10.0);
    approx(s, 60.0);
}

#[test]
fn span_size_clamped_at_end() {
    // start=2, span=3 → only one track fits.
    let s = span_size(&[50.0, 60.0, 70.0], 2, 3, 10.0);
    approx(s, 70.0);
}

#[test]
fn span_size_out_of_range_returns_zero() {
    let s = span_size(&[50.0, 60.0], 5, 1, 10.0);
    approx(s, 0.0);
}

// ============================================================================
// resolve_placements
// ============================================================================

#[test]
fn resolve_placements_explicit_passes_through() {
    let placed = resolve_placements(
        &[
            GridArea::at(0, 0),
            GridArea::area(0..=1, 1..=2),
            GridArea::at(2, 2),
        ],
        3,
    );
    assert_eq!(placed.len(), 3);
    assert_eq!(
        placed[0],
        ResolvedArea {
            row_start: 0,
            row_span: 1,
            col_start: 0,
            col_span: 1
        }
    );
    assert_eq!(
        placed[1],
        ResolvedArea {
            row_start: 0,
            row_span: 2,
            col_start: 1,
            col_span: 2
        }
    );
    assert_eq!(
        placed[2],
        ResolvedArea {
            row_start: 2,
            row_span: 1,
            col_start: 2,
            col_span: 1
        }
    );
}

#[test]
fn resolve_placements_auto_flow_row_major() {
    let placed = resolve_placements(
        &[
            GridArea::auto(),
            GridArea::auto(),
            GridArea::auto(),
            GridArea::auto(),
        ],
        2,
    );
    assert_eq!(
        placed[0],
        ResolvedArea {
            row_start: 0,
            row_span: 1,
            col_start: 0,
            col_span: 1
        }
    );
    assert_eq!(
        placed[1],
        ResolvedArea {
            row_start: 0,
            row_span: 1,
            col_start: 1,
            col_span: 1
        }
    );
    assert_eq!(
        placed[2],
        ResolvedArea {
            row_start: 1,
            row_span: 1,
            col_start: 0,
            col_span: 1
        }
    );
    assert_eq!(
        placed[3],
        ResolvedArea {
            row_start: 1,
            row_span: 1,
            col_start: 1,
            col_span: 1
        }
    );
}

#[test]
fn resolve_placements_auto_skips_explicit() {
    // Explicit at (0, 0); then two autos should fill (0, 1) and (1, 0).
    let placed = resolve_placements(&[GridArea::at(0, 0), GridArea::auto(), GridArea::auto()], 2);
    assert_eq!(placed[1].col_start, 1);
    assert_eq!(placed[1].row_start, 0);
    assert_eq!(placed[2].row_start, 1);
}

#[test]
fn resolve_placements_auto_row_with_explicit_column() {
    // Auto row + explicit col=1: should find first row where col 1 is free.
    let placed = resolve_placements(
        &[
            GridArea::at(0, 1),              // occupies (0, 1)
            GridArea::auto().columns(1..=1), // wants col 1, next free row
        ],
        2,
    );
    assert_eq!(
        placed[0],
        ResolvedArea {
            row_start: 0,
            row_span: 1,
            col_start: 1,
            col_span: 1
        }
    );
    assert_eq!(placed[1].col_start, 1);
    assert_eq!(placed[1].row_start, 1);
}

#[test]
fn resolve_placements_explicit_row_with_auto_column() {
    // Explicit row=2, auto col: first free column on that row.
    let placed = resolve_placements(
        &[
            GridArea::at(2, 0), // (2, 0)
            GridArea::row(2),   // wants row 2, auto col → finds col 1
        ],
        3,
    );
    assert_eq!(placed[1].row_start, 2);
    assert_eq!(placed[1].col_start, 1);
}

#[test]
fn resolve_placements_clamps_column_overflow() {
    // Explicit col_start past num_columns is clamped.
    let placed = resolve_placements(&[GridArea::at(0, 99)], 3);
    assert_eq!(placed[0].col_start, 2);
    assert_eq!(placed[0].col_span, 1);
}

#[test]
fn resolve_placements_span_clamped_to_grid_width() {
    // 4-cell span from col 1 in a 3-col grid clamps to span 2.
    let placed = resolve_placements(&[GridArea::area(0..=0, 1..=4)], 3);
    assert_eq!(placed[0].col_start, 1);
    assert_eq!(placed[0].col_span, 2);
}

#[test]
fn resolve_placements_empty_returns_empty() {
    assert!(resolve_placements(&[], 3).is_empty());
    assert!(resolve_placements(&[GridArea::auto()], 0).is_empty());
}

#[test]
fn resolve_placements_implicit_rows_for_explicit_below_declared() {
    // Grid only has rows declared up to 0; an explicit at row 4 should still
    // resolve through (the implicit-rows growth happens at layout time, but
    // the placement itself is unaffected by the row template).
    let placed = resolve_placements(&[GridArea::at(4, 1)], 3);
    assert_eq!(placed[0].row_start, 4);
}

// ============================================================================
// GridArea builder
// ============================================================================

#[test]
fn grid_area_at_is_single_cell() {
    let a = GridArea::at(2, 3);
    assert_eq!(a.row, AreaAxis::Explicit { start: 2, span: 1 });
    assert_eq!(a.column, AreaAxis::Explicit { start: 3, span: 1 });
}

#[test]
fn grid_area_area_inclusive_ranges() {
    let a = GridArea::area(1..=3, 0..=2);
    assert_eq!(a.row, AreaAxis::Explicit { start: 1, span: 3 });
    assert_eq!(a.column, AreaAxis::Explicit { start: 0, span: 3 });
}

#[test]
fn grid_area_row_column_helpers() {
    let r = GridArea::row(5);
    assert_eq!(r.row, AreaAxis::Explicit { start: 5, span: 1 });
    assert_eq!(r.column, AreaAxis::Auto);

    let c = GridArea::column(7);
    assert_eq!(c.row, AreaAxis::Auto);
    assert_eq!(c.column, AreaAxis::Explicit { start: 7, span: 1 });
}

#[test]
fn grid_area_chainable_rows_and_columns() {
    let a = GridArea::auto().rows(1..=2).columns(3..=4);
    assert_eq!(a.row, AreaAxis::Explicit { start: 1, span: 2 });
    assert_eq!(a.column, AreaAxis::Explicit { start: 3, span: 2 });
}

#[test]
fn grid_area_default_is_auto() {
    let a = GridArea::default();
    assert_eq!(a.row, AreaAxis::Auto);
    assert_eq!(a.column, AreaAxis::Auto);
}

// ============================================================================
// Grid view end-to-end layout
// ============================================================================

#[test]
fn grid_layout_two_fr_columns_two_explicit_rows() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Grid::new()
        .columns([Track::Fr(1.0), Track::Fr(1.0)])
        .rows([Track::Fixed(40.0), Track::Fixed(40.0)])
        .item(
            RectView::filled(Color::RED).size(20.0, 20.0),
            GridArea::at(0, 0),
        )
        .item(
            RectView::filled(Color::GREEN).size(20.0, 20.0),
            GridArea::at(0, 1),
        )
        .item(
            RectView::filled(Color::BLUE).size(20.0, 20.0),
            GridArea::at(1, 0),
        )
        .item(
            RectView::filled(Color::BLACK).size(20.0, 20.0),
            GridArea::at(1, 1),
        );
    let mut element = view.build(&mut build_ctx);

    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    // Total = 200 + 0 gap = 200 wide; 40+40 = 80 tall.
    approx(size.width, 200.0);
    approx(size.height, 80.0);
    let b = element.cached_child_bounds();
    approx(b[0].origin.x, 0.0);
    approx(b[1].origin.x, 100.0);
    approx(b[2].origin.y, 40.0);
    approx(b[3].origin.x, 100.0);
    approx(b[3].origin.y, 40.0);
}

#[test]
fn grid_layout_with_gap() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Grid::new()
        .columns([Track::Fixed(50.0), Track::Fixed(50.0)])
        .rows([Track::Fixed(30.0), Track::Fixed(30.0)])
        .gap(10.0)
        .item(
            RectView::filled(Color::RED).size(20.0, 20.0),
            GridArea::at(0, 0),
        )
        .item(
            RectView::filled(Color::GREEN).size(20.0, 20.0),
            GridArea::at(0, 1),
        )
        .item(
            RectView::filled(Color::BLUE).size(20.0, 20.0),
            GridArea::at(1, 0),
        );
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    // 50 + 10 + 50 = 110 wide; 30 + 10 + 30 = 70 tall.
    approx(size.width, 110.0);
    approx(size.height, 70.0);
    let b = element.cached_child_bounds();
    approx(b[0].origin.x, 0.0);
    approx(b[1].origin.x, 60.0);
    approx(b[2].origin.y, 40.0);
}

#[test]
fn grid_layout_column_span() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Grid::new()
        .columns([Track::Fr(1.0), Track::Fr(1.0), Track::Fr(1.0)])
        .rows([Track::Fixed(40.0)])
        .item(
            RectView::filled(Color::RED).size(20.0, 20.0),
            GridArea::area(0..=0, 0..=1), // spans cols 0-1
        )
        .item(
            RectView::filled(Color::GREEN).size(20.0, 20.0),
            GridArea::at(0, 2),
        );
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(300.0, 100.0)),
        &mut layout_ctx,
    );
    let b = element.cached_child_bounds();
    // First child spans cols 0+1: width = 100 + 100 = 200.
    approx(b[0].size.width, 200.0);
    approx(b[0].origin.x, 0.0);
    // Second child: col 2: width 100, origin.x = 200.
    approx(b[1].size.width, 100.0);
    approx(b[1].origin.x, 200.0);
}

#[test]
fn grid_layout_auto_track_uses_natural_size() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Grid::new()
        .columns([Track::Auto, Track::Fr(1.0)])
        .rows([Track::Fixed(50.0)])
        .item(
            RectView::filled(Color::RED).size(80.0, 30.0),
            GridArea::at(0, 0),
        )
        .item(
            RectView::filled(Color::GREEN).size(20.0, 20.0),
            GridArea::at(0, 1),
        );
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(300.0, 100.0)),
        &mut layout_ctx,
    );
    let b = element.cached_child_bounds();
    // Auto column sized to 80 (RectView natural width); Fr gets 300 - 80 = 220.
    approx(b[0].size.width, 80.0);
    approx(b[1].size.width, 220.0);
    approx(b[1].origin.x, 80.0);
}

#[test]
fn grid_layout_implicit_rows_grow_for_placement() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Grid::new()
        .columns([Track::Fr(1.0)])
        // No rows declared.
        .item(
            RectView::filled(Color::RED).size(20.0, 30.0),
            GridArea::at(0, 0),
        )
        .item(
            RectView::filled(Color::GREEN).size(20.0, 40.0),
            GridArea::at(1, 0),
        );
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.resolved_row_count(), 2);
    let b = element.cached_child_bounds();
    // Both implicit rows are Auto → take natural heights: 30 and 40.
    approx(b[0].size.height, 30.0);
    approx(b[1].size.height, 40.0);
    approx(b[1].origin.y, 30.0);
}

#[test]
fn grid_layout_empty_returns_zero() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view: Grid = Grid::new().columns([Track::Fr(1.0)]);
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut layout_ctx,
    );
    assert_eq!(size, Size::ZERO);
}

#[test]
fn grid_layout_no_columns_returns_zero() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Grid::new().item(
        RectView::filled(Color::RED).size(20.0, 20.0),
        GridArea::auto(),
    );
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut layout_ctx,
    );
    assert_eq!(size, Size::ZERO);
}

#[test]
fn grid_layout_overflow_records_event_on_width() {
    use crate::layout::{drain_layout_overflows, install_overflow_sink};

    let _guard = install_overflow_sink();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Two fixed cols of 200 each in a 100-wide bound → overflows by 300.
    let view = Grid::new()
        .columns([Track::Fixed(200.0), Track::Fixed(200.0)])
        .rows([Track::Fixed(30.0)])
        .item(
            RectView::filled(Color::RED).size(20.0, 20.0),
            GridArea::at(0, 0),
        )
        .item(
            RectView::filled(Color::GREEN).size(20.0, 20.0),
            GridArea::at(0, 1),
        );
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut layout_ctx,
    );
    let events = drain_layout_overflows();
    assert!(
        events.iter().any(|e| e.container_type == "Grid"),
        "expected a Grid overflow event, got {events:?}",
    );
}

#[test]
fn grid_rebuild_detects_track_template_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);

    let view = Grid::new()
        .columns([Track::Fr(1.0)])
        .rows([Track::Fixed(20.0)])
        .item(
            RectView::filled(Color::RED).size(10.0, 10.0),
            GridArea::at(0, 0),
        );
    let mut element = view.build(&mut build_ctx);
    element.dirty.clear_all();

    let new_view = Grid::new()
        .columns([Track::Fr(1.0), Track::Fr(1.0)])
        .rows([Track::Fixed(20.0)])
        .item(
            RectView::filled(Color::RED).size(10.0, 10.0),
            GridArea::at(0, 0),
        );
    let changed = new_view.rebuild(&mut element, &mut build_ctx);
    assert!(changed);
    assert!(element.dirty.needs_layout());
    assert_eq!(element.columns.len(), 2);
}

#[test]
fn grid_rebuild_detects_area_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);

    let view = Grid::new()
        .columns([Track::Fr(1.0), Track::Fr(1.0)])
        .rows([Track::Fixed(20.0)])
        .item(
            RectView::filled(Color::RED).size(10.0, 10.0),
            GridArea::at(0, 0),
        );
    let mut element = view.build(&mut build_ctx);
    element.dirty.clear_all();

    let new_view = Grid::new()
        .columns([Track::Fr(1.0), Track::Fr(1.0)])
        .rows([Track::Fixed(20.0)])
        .item(
            RectView::filled(Color::RED).size(10.0, 10.0),
            GridArea::at(0, 1),
        );
    let changed = new_view.rebuild(&mut element, &mut build_ctx);
    assert!(changed);
    assert!(element.dirty.needs_layout());
}

#[test]
fn grid_rebuild_no_op_when_unchanged() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);

    let view = Grid::new()
        .columns([Track::Fr(1.0)])
        .rows([Track::Fixed(20.0)])
        .item(
            RectView::filled(Color::RED).size(10.0, 10.0),
            GridArea::at(0, 0),
        );
    let mut element = view.build(&mut build_ctx);
    element.dirty.clear_all();

    let same_view = Grid::new()
        .columns([Track::Fr(1.0)])
        .rows([Track::Fixed(20.0)])
        .item(
            RectView::filled(Color::RED).size(10.0, 10.0),
            GridArea::at(0, 0),
        );
    let changed = same_view.rebuild(&mut element, &mut build_ctx);
    assert!(!changed);
    assert!(!element.dirty.needs_layout());
}

#[test]
fn grid_resolved_row_count_includes_implicit() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Grid::new()
        .columns([Track::Fr(1.0)])
        .rows([Track::Auto])
        .item(
            RectView::filled(Color::RED).size(10.0, 10.0),
            GridArea::at(3, 0), // forces 4 implicit rows
        );
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.resolved_row_count(), 4);
}

#[test]
fn track_shorthand_constructors() {
    assert_eq!(Track::fixed(40.0), Track::Fixed(40.0));
    assert_eq!(Track::fr(), Track::Fr(1.0));
    assert_eq!(Track::frac(2.5), Track::Fr(2.5));
    assert_eq!(Track::auto(), Track::Auto);
}

// ============================================================================
// Audit C-003 (wrapper sweep) / lens-react-solid-2: child reconciliation
// ============================================================================

use crate::component::context::BuildContext;
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{RebuildOutcome, View};
use crate::interaction::ElementId;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
struct OutcomeProbeView {
    value: i32,
    rebuild_count: Arc<AtomicUsize>,
    rebuild_ids: Arc<parking_lot::Mutex<Vec<Option<ElementId>>>>,
}

impl OutcomeProbeView {
    fn new(value: i32) -> Self {
        Self {
            value,
            rebuild_count: Arc::new(AtomicUsize::new(0)),
            rebuild_ids: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }
    }

    fn with_shared(&self, value: i32) -> Self {
        Self {
            value,
            rebuild_count: self.rebuild_count.clone(),
            rebuild_ids: self.rebuild_ids.clone(),
        }
    }
}

struct OutcomeProbeElement {
    id: ElementId,
    value: i32,
    dirty: DirtyFlags,
}

impl crate::component::traits::Element for OutcomeProbeElement {
    fn layout(
        &mut self,
        _constraints: crate::layout::BoxConstraints,
        _ctx: &mut LayoutCtx,
    ) -> crate::layout::Size {
        crate::layout::Size::ZERO
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: crate::layout::Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl View for OutcomeProbeView {
    type Element = OutcomeProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        OutcomeProbeElement {
            id: ElementId::new(),
            value: self.value,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        View::rebuild_outcome(self, element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        self.rebuild_count.fetch_add(1, Ordering::SeqCst);
        self.rebuild_ids.lock().push(ctx.current_element_id());
        if element.value != self.value {
            element.value = self.value;
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        }
    }
}

fn probe_grid(probe: OutcomeProbeView) -> Grid {
    Grid::new()
        .columns(vec![Track::Fr(1.0)])
        .item(probe, GridArea::auto())
}

fn child_flags(element: &mut GridElement) -> &mut DirtyFlags {
    element
        .children
        .first_mut()
        .and_then(|child| child.dirty_flags_mut())
        .expect("probe child is dirty-tracked")
}

/// lens-react-solid-2: a child content change (same areas) must surface
/// as a change — the old code computed `changed` from grid config only,
/// so child updates reported `false` and relayout was skipped.
#[test]
fn grid_reports_child_content_change() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);

    let probe = OutcomeProbeView::new(1);
    let mut element = View::build(&probe_grid(probe.clone()), &mut ctx);
    child_flags(&mut element).clear_all();
    child_flags(&mut element).mark_rebuild();

    let outcome = View::rebuild_outcome(&probe_grid(probe.with_shared(2)), &mut element, &mut ctx);
    assert!(
        outcome.any_change(),
        "a child content change must be reported by the grid, got {outcome:?}"
    );
    assert_eq!(
        outcome,
        RebuildOutcome::ContentChanged,
        "same-topology child update must be ContentChanged, not a \
         StructureChanged escalation"
    );
}

/// Audit C-003 sweep: clean dirty-tracked children must dirty-skip.
#[test]
fn grid_dirty_skips_clean_children() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);

    let probe = OutcomeProbeView::new(1);
    let count = probe.rebuild_count.clone();
    let mut element = View::build(&probe_grid(probe.clone()), &mut ctx);
    child_flags(&mut element).clear_all();

    let _ = View::rebuild(&probe_grid(probe.with_shared(1)), &mut element, &mut ctx);
    assert_eq!(
        count.load(Ordering::SeqCst),
        0,
        "a clean dirty-tracked child must dirty-skip instead of being \
         unconditionally rebuilt"
    );
}

/// Audit C-003 sweep: child rebuilds must run under the CHILD's id.
#[test]
fn grid_rebuilds_child_under_child_element_id() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);

    let probe = OutcomeProbeView::new(1);
    let ids = probe.rebuild_ids.clone();
    let mut element = View::build(&probe_grid(probe.clone()), &mut ctx);
    let child_id = element.children.first().unwrap().as_ref().element_id();
    child_flags(&mut element).clear_all();
    child_flags(&mut element).mark_rebuild();

    let (_, matched) = crate::reconciler::Reconciler::reconcile_any_with_outcome(
        &probe_grid(probe.with_shared(2)),
        &mut element,
        &mut ctx,
    );
    assert!(matched);

    assert_eq!(
        ids.lock().last().copied().flatten(),
        Some(child_id),
        "child rebuild must run under the child element id (audit C-003)"
    );
}
