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
// line_ranges_from_sizes
// ============================================================================

#[test]
fn line_ranges_single_line_fits() {
    let sizes = vec![
        Size::new(40.0, 20.0),
        Size::new(30.0, 20.0),
        Size::new(20.0, 20.0),
    ];
    // 40 + 5 + 30 + 5 + 20 = 100, available = 200 → single line.
    let ranges = line_ranges_from_sizes(&sizes, Axis::Horizontal, 5.0, 200.0);
    assert_eq!(ranges, vec![(0, 3)]);
}

#[test]
fn line_ranges_breaks_on_overflow() {
    let sizes = vec![
        Size::new(60.0, 20.0),
        Size::new(60.0, 20.0),
        Size::new(60.0, 20.0),
    ];
    // 60 + 5 + 60 = 125 ≤ 130; + 5 + 60 = 190 > 130 → break before third.
    let ranges = line_ranges_from_sizes(&sizes, Axis::Horizontal, 5.0, 130.0);
    assert_eq!(ranges, vec![(0, 2), (2, 3)]);
}

#[test]
fn line_ranges_oversized_child_gets_own_line() {
    let sizes = vec![
        Size::new(50.0, 20.0),
        Size::new(200.0, 20.0),
        Size::new(30.0, 20.0),
    ];
    // available=100: first child fits (50), second alone exceeds but
    // still gets its own line (we never produce an empty line), third
    // fits on its own line because next_main(30) ≤ 100.
    let ranges = line_ranges_from_sizes(&sizes, Axis::Horizontal, 5.0, 100.0);
    assert_eq!(ranges, vec![(0, 1), (1, 2), (2, 3)]);
}

#[test]
fn line_ranges_empty_returns_empty() {
    let ranges = line_ranges_from_sizes(&[], Axis::Horizontal, 5.0, 100.0);
    assert!(ranges.is_empty());
}

#[test]
fn line_ranges_vertical_axis() {
    let sizes = vec![
        Size::new(20.0, 50.0),
        Size::new(20.0, 60.0),
        Size::new(20.0, 30.0),
    ];
    // Main axis = vertical: extract height. 50 + 5 + 60 = 115 > 100 → break.
    let ranges = line_ranges_from_sizes(&sizes, Axis::Vertical, 5.0, 100.0);
    assert_eq!(ranges, vec![(0, 1), (1, 3)]);
}

// ============================================================================
// main_alignment_offsets
// ============================================================================

#[test]
fn alignment_start_no_offset() {
    let (start, extra) = main_alignment_offsets(WrapAlignment::Start, 50.0, 3);
    approx(start, 0.0);
    approx(extra, 0.0);
}

#[test]
fn alignment_center_half_leftover() {
    let (start, extra) = main_alignment_offsets(WrapAlignment::Center, 50.0, 3);
    approx(start, 25.0);
    approx(extra, 0.0);
}

#[test]
fn alignment_end_full_leftover() {
    let (start, extra) = main_alignment_offsets(WrapAlignment::End, 50.0, 3);
    approx(start, 50.0);
    approx(extra, 0.0);
}

#[test]
fn alignment_space_between_distributes_between_only() {
    // leftover = 60, n = 4 → 60 / 3 = 20 per gap; no end padding.
    let (start, extra) = main_alignment_offsets(WrapAlignment::SpaceBetween, 60.0, 4);
    approx(start, 0.0);
    approx(extra, 20.0);
}

#[test]
fn alignment_space_between_single_item_zero() {
    let (start, extra) = main_alignment_offsets(WrapAlignment::SpaceBetween, 60.0, 1);
    approx(start, 0.0);
    approx(extra, 0.0);
}

#[test]
fn alignment_space_around_half_pad_at_ends() {
    // leftover = 60, n = 3 → slot = 20; start = 10; extra = 20.
    let (start, extra) = main_alignment_offsets(WrapAlignment::SpaceAround, 60.0, 3);
    approx(start, 10.0);
    approx(extra, 20.0);
}

#[test]
fn alignment_space_evenly_equal_gaps() {
    // leftover = 60, n = 3 → slot = 60/4 = 15.
    let (start, extra) = main_alignment_offsets(WrapAlignment::SpaceEvenly, 60.0, 3);
    approx(start, 15.0);
    approx(extra, 15.0);
}

#[test]
fn alignment_zero_leftover_no_offset() {
    for a in [
        WrapAlignment::Start,
        WrapAlignment::Center,
        WrapAlignment::End,
        WrapAlignment::SpaceBetween,
        WrapAlignment::SpaceAround,
        WrapAlignment::SpaceEvenly,
    ] {
        let (start, extra) = main_alignment_offsets(a, 0.0, 3);
        approx(start, 0.0);
        approx(extra, 0.0);
    }
}

// ============================================================================
// Wrap view end-to-end
// ============================================================================

#[test]
fn wrap_single_line_fits() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Wrap::horizontal((
        RectView::filled(Color::RED).size(40.0, 20.0),
        RectView::filled(Color::GREEN).size(40.0, 20.0),
        RectView::filled(Color::BLUE).size(40.0, 20.0),
    ))
    .spacing(10.0);
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    // 40 + 10 + 40 + 10 + 40 = 140 wide; one line, max cross = 20.
    approx(size.width, 140.0);
    approx(size.height, 20.0);
    assert_eq!(element.line_count(), 1);
    let b = element.cached_child_bounds();
    approx(b[0].origin.x, 0.0);
    approx(b[1].origin.x, 50.0);
    approx(b[2].origin.x, 100.0);
}

#[test]
fn wrap_breaks_to_next_line() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Wrap::horizontal((
        RectView::filled(Color::RED).size(40.0, 20.0),
        RectView::filled(Color::GREEN).size(40.0, 30.0),
        RectView::filled(Color::BLUE).size(40.0, 20.0),
    ))
    .spacing(5.0)
    .run_spacing(8.0);
    let mut element = view.build(&mut build_ctx);
    // available_main = 100: 40 + 5 + 40 = 85 fits; +5+40 = 130 > 100 → break.
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.line_count(), 2);
    let b = element.cached_child_bounds();
    // Line 0: rect 0 at (0, 0); rect 1 at (45, 0) — line cross = 30.
    approx(b[0].origin.x, 0.0);
    approx(b[0].origin.y, 0.0);
    approx(b[1].origin.x, 45.0);
    approx(b[1].origin.y, 0.0);
    // Line 1: rect 2 at (0, 30 + 8 = 38).
    approx(b[2].origin.x, 0.0);
    approx(b[2].origin.y, 38.0);
    // Total height = 30 + 8 + 20 = 58.
    approx(size.height, 58.0);
}

#[test]
fn wrap_vertical_axis_breaks_columns() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Wrap::vertical((
        RectView::filled(Color::RED).size(20.0, 40.0),
        RectView::filled(Color::GREEN).size(30.0, 40.0),
        RectView::filled(Color::BLUE).size(20.0, 40.0),
    ))
    .spacing(5.0)
    .run_spacing(10.0);
    let mut element = view.build(&mut build_ctx);
    // Main = vertical, available_main = 100. 40 + 5 + 40 = 85; +5+40 = 130 > 100 → break.
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 100.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.line_count(), 2);
    let b = element.cached_child_bounds();
    // Line 0: items at y=0 and y=45. Line cross-axis (horizontal) width = 30.
    approx(b[0].origin.y, 0.0);
    approx(b[1].origin.y, 45.0);
    // Line 1: third item at x = 30 + 10 = 40.
    approx(b[2].origin.x, 40.0);
}

#[test]
fn wrap_cross_alignment_center() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Wrap::horizontal((
        RectView::filled(Color::RED).size(40.0, 20.0),
        RectView::filled(Color::GREEN).size(40.0, 40.0),
    ))
    .spacing(5.0)
    .cross_alignment(WrapCrossAlignment::Center);
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    let b = element.cached_child_bounds();
    // Line cross size = 40; first child (cross 20) centered → y = (40-20)/2 = 10.
    approx(b[0].origin.y, 10.0);
    approx(b[1].origin.y, 0.0);
}

#[test]
fn wrap_alignment_space_between() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Wrap::horizontal((
        RectView::filled(Color::RED).size(20.0, 10.0),
        RectView::filled(Color::GREEN).size(20.0, 10.0),
        RectView::filled(Color::BLUE).size(20.0, 10.0),
    ))
    .spacing(0.0)
    .alignment(WrapAlignment::SpaceBetween);
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut layout_ctx,
    );
    // leftover = 100 - 60 = 40; SpaceBetween: extra = 40 / 2 = 20 between.
    let b = element.cached_child_bounds();
    approx(b[0].origin.x, 0.0);
    approx(b[1].origin.x, 40.0);
    approx(b[2].origin.x, 80.0);
}

#[test]
fn wrap_alignment_center_offsets_line() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Wrap::horizontal((
        RectView::filled(Color::RED).size(20.0, 10.0),
        RectView::filled(Color::GREEN).size(20.0, 10.0),
    ))
    .spacing(0.0)
    .alignment(WrapAlignment::Center);
    let mut element = view.build(&mut build_ctx);
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut layout_ctx,
    );
    // leftover = 60; Center: start = 30.
    let b = element.cached_child_bounds();
    approx(b[0].origin.x, 30.0);
    approx(b[1].origin.x, 50.0);
}

#[test]
fn wrap_empty_returns_zero() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Wrap::horizontal(()).spacing(8.0);
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut layout_ctx,
    );
    assert_eq!(size, Size::ZERO);
    assert_eq!(element.line_count(), 0);
}

#[test]
fn wrap_rebuild_detects_spacing_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);

    let view = Wrap::horizontal((RectView::filled(Color::RED).size(10.0, 10.0),)).spacing(2.0);
    let mut element = view.build(&mut build_ctx);
    element.dirty.clear_all();

    let new_view = Wrap::horizontal((RectView::filled(Color::RED).size(10.0, 10.0),)).spacing(8.0);
    let changed = new_view.rebuild(&mut element, &mut build_ctx);
    assert!(changed);
    assert!(element.dirty.needs_layout());
}

#[test]
fn wrap_rebuild_no_op_when_unchanged() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);

    let view = Wrap::horizontal((RectView::filled(Color::RED).size(10.0, 10.0),)).spacing(8.0);
    let mut element = view.build(&mut build_ctx);
    element.dirty.clear_all();

    let same = Wrap::horizontal((RectView::filled(Color::RED).size(10.0, 10.0),)).spacing(8.0);
    let changed = same.rebuild(&mut element, &mut build_ctx);
    assert!(!changed);
    assert!(!element.dirty.needs_layout());
}

#[test]
fn wrap_rebuild_detects_alignment_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);

    let view = Wrap::horizontal((RectView::filled(Color::RED).size(10.0, 10.0),));
    let mut element = view.build(&mut build_ctx);
    element.dirty.clear_all();

    let new_view = Wrap::horizontal((RectView::filled(Color::RED).size(10.0, 10.0),))
        .alignment(WrapAlignment::Center);
    let changed = new_view.rebuild(&mut element, &mut build_ctx);
    assert!(changed);
}

#[test]
fn wrap_default_alignment_is_start() {
    assert_eq!(WrapAlignment::default(), WrapAlignment::Start);
    assert_eq!(WrapCrossAlignment::default(), WrapCrossAlignment::Start);
}
