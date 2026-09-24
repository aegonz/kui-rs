//! Scroll-axis viewport sizing: hug under loose bounds, fill under tight.
//!
//! Pins the `viewport_axis_size_bc` scroll-axis arm: a LOOSE bounded scroll
//! axis hugs the content (clamped into `[min, max]`), a TIGHT one fills
//! exactly, and content longer than the bound clamps to `max` (scrollable)
//! exactly as the pre-hug greedy arm did. The unbounded arm is pinned by
//! `horizontal_scroll_view_unconstrained_width_uses_content_width`.

use super::support::*;

fn layout_once(
    view: ScrollView<impl crate::component::View + 'static>,
    constraints: BoxConstraints,
) -> (ScrollViewElement, Size) {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(&mut element, constraints, &mut layout_ctx);
    (element, size)
}

#[test]
fn pre_layout_offset_is_latent_until_first_bounded_scroll_view_layout() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = ScrollView::new(RectView::new().size(500.0, 1_000.0))
        .direction(ScrollDirection::Both)
        .build(&mut build_ctx);

    element.set_scroll_offset(ScrollOffset::new(250.0, 900.0));

    assert_eq!(element.scroll_offset(), ScrollOffset::new(250.0, 900.0));
    assert_eq!(element.render_scroll_offset, ScrollOffset::ZERO);
    assert_eq!(element.cached_child_bounds[0].origin, Point::ZERO);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 400.0)),
        &mut layout_ctx,
    );

    assert_eq!(element.scroll_offset(), ScrollOffset::new(200.0, 600.0));
    assert_eq!(
        element.render_scroll_offset,
        ScrollOffset::new(200.0, 600.0)
    );
    assert_eq!(
        element.cached_child_bounds[0].origin,
        Point::new(-200.0, -600.0)
    );
}

#[test]
fn pre_layout_offset_survives_unbounded_scroll_view_layout_for_bounded_restretch() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = ScrollView::new(RectView::new().size(500.0, 1_000.0))
        .direction(ScrollDirection::Both)
        .build(&mut build_ctx);

    element.set_scroll_offset(ScrollOffset::new(250.0, 900.0));
    Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    assert_eq!(element.scroll_offset(), ScrollOffset::new(250.0, 900.0));
    assert_eq!(element.render_scroll_offset, ScrollOffset::ZERO);
    assert_eq!(element.cached_child_bounds[0].origin, Point::ZERO);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 400.0)),
        &mut layout_ctx,
    );

    assert_eq!(element.scroll_offset(), ScrollOffset::new(200.0, 600.0));
    assert_eq!(
        element.cached_child_bounds[0].origin,
        Point::new(-200.0, -600.0)
    );
}

#[test]
fn vertical_scroll_view_hugs_short_content_under_loose_bound() {
    // Content 300x120 under a loose 0..=720 height bound (the `.max_height`
    // shape): the viewport hugs the 120px content instead of inflating to
    // the 720px bound.
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 120.0));
    let (element, size) = layout_once(
        view,
        BoxConstraints::new(Size::new(300.0, 0.0), Size::new(300.0, 720.0)),
    );
    assert_eq!(size, Size::new(300.0, 120.0));
    assert_eq!(element.viewport_size(), Size::new(300.0, 120.0));
    assert_eq!(element.content_size(), Size::new(300.0, 120.0));
}

#[test]
fn vertical_scroll_view_clamps_long_content_to_loose_max() {
    // Content taller than the loose bound still clamps to max — scrollable,
    // capped content remains scrollable at the finite maximum.
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0));
    let (element, size) = layout_once(
        view,
        BoxConstraints::new(Size::new(300.0, 0.0), Size::new(300.0, 720.0)),
    );
    assert_eq!(size, Size::new(300.0, 720.0));
    assert_eq!(element.viewport_size(), Size::new(300.0, 720.0));
    assert_eq!(element.content_size(), Size::new(300.0, 2000.0));
}

#[test]
fn vertical_scroll_view_respects_loose_min_below_content() {
    // A loose bound with a nonzero floor raises a shorter viewport to min.
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 40.0));
    let (element, size) = layout_once(
        view,
        BoxConstraints::new(Size::new(300.0, 100.0), Size::new(300.0, 720.0)),
    );
    assert_eq!(size, Size::new(300.0, 100.0));
    assert_eq!(element.viewport_size(), Size::new(300.0, 100.0));
}

#[test]
fn vertical_scroll_view_fills_tight_bound_with_short_content() {
    // Tight constraints keep filling exactly (min == max): the vertical
    // counterpart of `horizontal_scroll_view_ignores_scroll_when_content_fits`.
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 120.0));
    let (element, size) = layout_once(view, BoxConstraints::tight(Size::new(300.0, 500.0)));
    assert_eq!(size, Size::new(300.0, 500.0));
    assert_eq!(element.viewport_size(), Size::new(300.0, 500.0));
}

#[test]
fn both_direction_hugs_both_axes_under_loose_bounds() {
    let view = ScrollView::new(RectView::new().fill(Color::RED).size(150.0, 120.0))
        .direction(ScrollDirection::Both);
    let (element, size) = layout_once(
        view,
        BoxConstraints::new(Size::ZERO, Size::new(400.0, 720.0)),
    );
    assert_eq!(size, Size::new(150.0, 120.0));
    assert_eq!(element.viewport_size(), Size::new(150.0, 120.0));
}

#[test]
fn cross_axis_still_takes_loose_bounded_max() {
    // The CROSS axis keeps the greedy arm: a vertical scroll view under a
    // loose 0..=400 width bound with 150-wide content still spans 400.
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(150.0, 120.0));
    let (element, size) = layout_once(
        view,
        BoxConstraints::new(Size::ZERO, Size::new(400.0, 720.0)),
    );
    assert_eq!(size, Size::new(400.0, 120.0));
    assert_eq!(element.viewport_size(), Size::new(400.0, 120.0));
}

#[test]
fn auto_scrollbar_keeps_its_identity_across_measure_and_restretch_passes() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2_000.0))
        .build(&mut build_ctx);

    // A bounded restretch pass sees overflow and materializes the Auto bar.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    let first_slot = element
        .scrollbar_slot(Axis::Vertical)
        .expect("bounded overflow should materialize a vertical scrollbar");
    let first_id = element.children[first_slot].element_id();

    // Stack measurement probes the main axis unbounded, where the viewport
    // hugs content. That non-authoritative sizing probe must not mutate live
    // scrollbar topology; otherwise every full layout unmounts/remounts the
    // bar even when its stable id masks the churn from routing.
    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(300.0, 0.0), Size::new(300.0, f32::INFINITY)),
        &mut layout_ctx,
    );
    let probe_slot = element
        .scrollbar_slot(Axis::Vertical)
        .expect("unbounded sizing probe must preserve the live scrollbar node");
    assert_eq!(element.children[probe_slot].element_id(), first_id);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );

    let restored_slot = element
        .scrollbar_slot(Axis::Vertical)
        .expect("restretch should restore the vertical scrollbar");
    assert_eq!(element.children[restored_slot].element_id(), first_id);
}

#[test]
fn two_axis_partial_probe_keeps_auto_bar_identity_per_unbounded_axis() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = ScrollView::new(RectView::new().size(1_000.0, 1_000.0))
        .direction(ScrollDirection::Both)
        .build(&mut build_ctx);
    let bounded = BoxConstraints::tight(Size::new(300.0, 200.0));

    Element::layout(&mut element, bounded, &mut layout_ctx);
    let vertical_slot = element
        .scrollbar_slot(Axis::Vertical)
        .expect("bounded vertical overflow must create an Auto bar");
    let vertical_id = element.children[vertical_slot].element_id();

    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(300.0, 0.0), Size::new(300.0, f32::INFINITY)),
        &mut layout_ctx,
    );
    let probe_slot = element
        .scrollbar_slot(Axis::Vertical)
        .expect("an unbounded height probe must retain the inert vertical node");
    assert_eq!(element.children[probe_slot].element_id(), vertical_id);

    Element::layout(&mut element, bounded, &mut layout_ctx);
    let restored_slot = element.scrollbar_slot(Axis::Vertical).unwrap();
    assert_eq!(element.children[restored_slot].element_id(), vertical_id);
}

#[test]
fn live_offset_survives_unbounded_measure_for_bounded_restretch() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2_000.0))
        .build(&mut build_ctx);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    element.set_scroll_offset(ScrollOffset::new(0.0, 600.0));
    assert_eq!(
        element.cached_child_bounds[0].origin.y, -600.0,
        "an immediate programmatic offset must refresh paint and hit-test geometry without waiting for layout",
    );

    // VStack and a fill Frame first measure the scroll axis unbounded, then
    // restretch the same element with a bounded extent. Layout cannot know at
    // the unbounded call whether it is a transient measurement or the final
    // proposal, so eagerly clamping its content-sized viewport to offset zero
    // here would make every ordinary full layout snap a live scroller to the
    // top before the restretch pass can run.
    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(300.0, 0.0), Size::new(300.0, f32::INFINITY)),
        &mut layout_ctx,
    );
    assert_eq!(
        element.scroll_offset(),
        ScrollOffset::new(0.0, 600.0),
        "an unbounded natural-size measurement must preserve live scroll state",
    );
    assert_eq!(
        element.cached_child_bounds[0].origin.y, 0.0,
        "while an unbounded layout is authoritative for rendering, preserved state must not shift or clip the leading content",
    );

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(
        element.scroll_offset(),
        ScrollOffset::new(0.0, 600.0),
        "the bounded restretch must resume at the pre-measure offset",
    );
    assert_eq!(element.cached_child_bounds[0].origin.y, -600.0);
}

#[test]
fn two_axis_mixed_bounded_probe_preserves_the_unbounded_axis_offset() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = ScrollView::new(RectView::new().size(2_000.0, 2_000.0))
        .direction(ScrollDirection::Both)
        .build(&mut build_ctx);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    element.set_scroll_offset(ScrollOffset::new(500.0, 600.0));

    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(300.0, 0.0), Size::new(300.0, f32::INFINITY)),
        &mut layout_ctx,
    );
    assert_eq!(
        element.scroll_offset(),
        ScrollOffset::new(500.0, 600.0),
        "bounded width must not authorize clamping the unbounded height axis",
    );
    assert_eq!(element.cached_child_bounds[0].origin.x, -500.0);
    assert_eq!(
        element.cached_child_bounds[0].origin.y, 0.0,
        "the preserved unbounded-axis state must remain inert for paint and hit testing",
    );

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.cached_child_bounds[0].origin.y, -600.0);
}
