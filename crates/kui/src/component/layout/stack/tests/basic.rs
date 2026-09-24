//! Basic stack construction, measurement, child-bounds placement,
//! and per-axis alignment.

use super::support::*;

#[test]
fn test_stack_layout_vertical() {
    let layout = StackLayout::vertical(8.0, HorizontalAlignment::Leading);
    assert!(matches!(layout.axis, Axis::Vertical));
    assert_eq!(layout.spacing, 8.0);
}

#[test]
fn test_stack_layout_horizontal() {
    let layout = StackLayout::horizontal(8.0, VerticalAlignment::Center);
    assert!(matches!(layout.axis, Axis::Horizontal));
    assert_eq!(layout.spacing, 8.0);
}

#[test]
fn test_stack_element_empty() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let mut stack = StackElement::new(
        StackLayout::vertical(8.0, HorizontalAlignment::Leading),
        vec![],
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut ctx,
    );
    assert_eq!(size, Size::ZERO);
}

#[test]
fn test_stack_element_single_child() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![make_fixed_element(50.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::vertical(8.0, HorizontalAlignment::Leading),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut ctx,
    );
    assert_eq!(size.width, 50.0);
    assert_eq!(size.height, 30.0);
}

#[test]
fn test_stack_element_accepts_external_child_bounds() {
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_fixed_element(20.0, 10.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(8.0, HorizontalAlignment::Leading),
        children,
    );

    Element::set_child_bound(&mut stack, 1, Rect::from_xywh(12.0, 14.0, 40.0, 24.0));
    Element::set_child_bound(&mut stack, 99, Rect::from_xywh(1.0, 1.0, 1.0, 1.0));

    let bounds = Element::cached_child_bounds(&stack);
    assert_eq!(bounds.len(), 2);
    assert_eq!(bounds[0], Rect::ZERO);
    assert_eq!(bounds[1], Rect::from_xywh(12.0, 14.0, 40.0, 24.0));
}

#[test]
fn test_stack_element_vertical_multiple() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(50.0, 20.0),
        make_fixed_element(60.0, 30.0),
        make_fixed_element(40.0, 25.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(10.0, HorizontalAlignment::Leading),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut ctx,
    );

    // Width should be max of children
    assert_eq!(size.width, 60.0);
    // Height should be sum of heights + spacing
    assert_eq!(size.height, 20.0 + 30.0 + 25.0 + 10.0 * 2.0); // 95.0
}

#[test]
fn test_stack_element_horizontal_multiple() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(50.0, 20.0),
        make_fixed_element(60.0, 30.0),
        make_fixed_element(40.0, 25.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(10.0, VerticalAlignment::Top),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(300.0, 100.0)),
        &mut ctx,
    );

    // Width should be sum of widths + spacing
    assert_eq!(size.width, 50.0 + 60.0 + 40.0 + 10.0 * 2.0); // 170.0
    // Height should be max of children
    assert_eq!(size.height, 30.0);
}

#[test]
fn test_stack_element_layout_children_positions() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(50.0, 20.0),
        make_fixed_element(50.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(10.0, HorizontalAlignment::Leading),
        children,
    );

    // layout-v2: single-pass `layout` measures *and* positions children into
    // local `cached_child_bounds`; the old explicit `layout_children` is gone.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut ctx,
    );

    let bounds = Element::cached_child_bounds(&stack);
    // First child at top
    assert_eq!(bounds[0], Rect::from_xywh(0.0, 0.0, 50.0, 20.0));
    // Second child below first + spacing
    assert_eq!(bounds[1], Rect::from_xywh(0.0, 30.0, 50.0, 30.0));
}

#[test]
fn test_stack_element_alignment_center() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(30.0, 20.0),
        make_fixed_element(50.0, 20.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Center),
        children,
    );

    // layout-v2: single-pass — children are positioned during `layout`. The
    // container box is the stack's own measured size; centering is relative
    // to the widest child (50), so the stack reports width 50 and both
    // children center within it.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        &mut ctx,
    );

    let bounds = Element::cached_child_bounds(&stack);
    // Narrower child centered within the 50-wide container: (50 - 30) / 2 = 10
    assert_eq!(bounds[0].origin.x, 10.0);
    // Wider child fills the container: (50 - 50) / 2 = 0
    assert_eq!(bounds[1].origin.x, 0.0);
}

#[test]
fn hstack_first_text_baseline_aligns_baselines_across_children() {
    // Two children of different heights, each reporting a different first
    // baseline. With `VerticalAlignment::FirstTextBaseline`, the row's
    // baseline line is the max(first_baselines) = 18; each child is
    // positioned so its baseline lands on that line.
    //
    //   child A: height=20, first_baseline=12 -> y = 18 - 12 =  6
    //   child B: height=24, first_baseline=18 -> y = 18 - 18 =  0
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_baseline_element(30.0, 20.0, 12.0, 12.0),
        make_baseline_element(30.0, 24.0, 18.0, 18.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::FirstTextBaseline),
        children,
    );

    // layout-v2: single-pass `layout` arranges children; baseline alignment
    // is cross-axis and references the row's max baseline (computed from the
    // children), so the y positions are unchanged by the container clamp.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 100.0)),
        &mut ctx,
    );

    let bounds = Element::cached_child_bounds(&stack);
    let a = bounds[0];
    let b = bounds[1];
    assert!(
        (a.origin.y - 6.0).abs() < f32::EPSILON,
        "child A y = {} (want 6.0)",
        a.origin.y,
    );
    assert!(
        (b.origin.y - 0.0).abs() < f32::EPSILON,
        "child B y = {} (want 0.0)",
        b.origin.y,
    );
    // Baselines coincide on the same horizontal line.
    assert!(((a.origin.y + 12.0) - (b.origin.y + 18.0)).abs() < f32::EPSILON);
}

#[test]
fn hstack_last_text_baseline_aligns_to_bottom_baseline() {
    // Same arrangement but with `LastTextBaseline`. The baseline line is
    // max(last_baselines) = 22, so each child's last baseline lands on it.
    //
    //   child A: height=20, last_baseline=14 -> y = 22 - 14 =  8
    //   child B: height=30, last_baseline=22 -> y = 22 - 22 =  0
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_baseline_element(30.0, 20.0, 6.0, 14.0),
        make_baseline_element(30.0, 30.0, 8.0, 22.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::LastTextBaseline),
        children,
    );

    // layout-v2: single-pass — children arranged during `layout`.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 100.0)),
        &mut ctx,
    );

    let bounds = Element::cached_child_bounds(&stack);
    let a = bounds[0];
    let b = bounds[1];
    assert!((a.origin.y - 8.0).abs() < f32::EPSILON);
    assert!((b.origin.y - 0.0).abs() < f32::EPSILON);
}

#[test]
fn hstack_baseline_alignment_falls_back_to_top_for_non_text_children() {
    // Children that report no baseline (e.g. plain rects) must not crash
    // the baseline path; they fall back to Top alignment (y = 0).
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(30.0, 20.0),
        make_fixed_element(30.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::FirstTextBaseline),
        children,
    );

    // layout-v2: single-pass — children arranged during `layout`.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 100.0)),
        &mut ctx,
    );

    let bounds = Element::cached_child_bounds(&stack);
    assert_eq!(bounds[0].origin.y, 0.0);
    assert_eq!(bounds[1].origin.y, 0.0);
}

#[test]
fn hstack_baseline_alignment_falls_back_for_mixed_children() {
    // Mixed row: one child has a baseline (12), one doesn't. The baseline
    // line is 12 (the only reporting child). The baseline-aware child
    // anchors to it; the non-text child degrades cleanly to Top via the
    // `guide_value_with_baseline` `unwrap_or(0.0)` fallback.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_baseline_element(30.0, 20.0, 12.0, 14.0),
        make_fixed_element(30.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::FirstTextBaseline),
        children,
    );

    // layout-v2: single-pass — children arranged during `layout`.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 100.0)),
        &mut ctx,
    );

    let bounds = Element::cached_child_bounds(&stack);
    // Baseline child sits with its baseline on the line (line=12, baseline=12 -> y=0).
    assert_eq!(bounds[0].origin.y, 0.0);
    // Non-text child anchors to top (guide=0, line=12 -> y=12).
    assert_eq!(bounds[1].origin.y, 12.0);
}

// ---------------------------------------------------------------------------
// Invariant 1: a finite proposal max is a hard ceiling on the *reported*
// main-axis size — even under the default `Visible` overflow, where children
// keep their natural sizes and overflow. The reported size must never exceed
// the finite proposal (protocol soundness), which stops oversized stacks from
// being centered into negative coordinates and spilling over siblings.
// ---------------------------------------------------------------------------

#[test]
fn hstack_clamps_reported_width_to_exact_proposal() {
    // Three 300px children (900 natural) proposed Exact(596): the stack
    // must report width <= 596, not 900. (Default Visible overflow.)
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(300.0, 40.0),
        make_fixed_element(300.0, 40.0),
        make_fixed_element(300.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(SizeConstraint::Exact(596.0), SizeConstraint::AtMost(40.0)),
        &mut ctx,
    );
    assert!(
        size.width <= 596.0 + 0.01,
        "reported width clamped, got {}",
        size.width
    );
}

#[test]
fn vstack_clamps_reported_height_to_at_most_proposal() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(60.0, 200.0),
        make_fixed_element(60.0, 200.0),
        make_fixed_element(60.0, 200.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(SizeConstraint::AtMost(300.0), SizeConstraint::AtMost(300.0)),
        &mut ctx,
    );
    assert!(
        size.height <= 300.0 + 0.01,
        "reported height clamped, got {}",
        size.height
    );
}

#[test]
fn unconstrained_main_axis_keeps_natural_size() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(300.0, 40.0),
        make_fixed_element(300.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(SizeConstraint::Unconstrained, SizeConstraint::AtMost(40.0)),
        &mut ctx,
    );
    assert!(
        (size.width - 600.0).abs() < 0.01,
        "unconstrained keeps natural sum, got {}",
        size.width
    );
}

// ---------------------------------------------------------------------------
// Geometric overflow detection: once Invariant 1 clamps the reported width
// below the natural child sum, the children still keep their natural sizes
// and spill past the clamped container. `layout_children` must record an
// enriched `LayoutOverflowEvent` carrying the container's window origin so
// the debug overlay can place the box and `assert_no_layout_overflows` fires.
// ---------------------------------------------------------------------------

#[test]
fn clamped_stack_records_geometric_overflow_event() {
    // layout-v2: the single-pass `layout` arranges children against the
    // stack's own resolved box at LOCAL origin `Point::ZERO` (the parent's
    // transform applies the absolute offset at render time). The old
    // two-phase `layout_children(bounds_with_origin)` path — which threaded an
    // explicit container origin (10, 20) into the overflow event — is gone, so
    // the recorded `container_origin` is now `ZERO`. The geometric-overflow
    // *detection* (the picker behavior this test guards) is unchanged: a
    // clamped stack with spilling children still records an event with a
    // positive right overhang.
    let _g = crate::layout::install_overflow_sink();
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(300.0, 40.0),
        make_fixed_element(300.0, 40.0),
        make_fixed_element(300.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    let _size = Element::layout(
        &mut stack,
        bc_from_constraints(SizeConstraint::Exact(596.0), SizeConstraint::Exact(40.0)),
        &mut ctx,
    );

    let events = crate::layout::drain_layout_overflows();
    let e = events
        .iter()
        .find(|e| e.container_type == "Stack")
        .expect("clamped stack with spilling children records a geometric overflow event");
    assert_eq!(e.container_origin, crate::layout::Point::ZERO);
    assert!(e.overflow_right() > 0.0, "right overhang reported");
}
