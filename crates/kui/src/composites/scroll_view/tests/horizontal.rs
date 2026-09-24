//! Horizontal-axis scroll behavior.

use super::support::*;

#[test]
fn horizontal_scroll_offset_survives_unconstrained_axis_remeasure() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::horizontal(RectView::new().fill(Color::RED).size(500.0, 30.0));
    let mut element = view.build(&mut build_ctx);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 30.0)),
        &mut layout_ctx,
    );
    element.set_scroll_offset(ScrollOffset::new(80.0, 0.0));
    assert_eq!(element.scroll_offset().x, 80.0);

    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(0.0, 30.0), Size::new(f32::INFINITY, 30.0)),
        &mut layout_ctx,
    );

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 30.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.scroll_offset().x, 80.0);
}

#[test]
fn horizontal_scroll_view_unconstrained_width_uses_content_width() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::horizontal(RectView::new().fill(Color::RED).size(500.0, 30.0));
    let mut element = view.build(&mut build_ctx);

    let size = Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(0.0, 30.0), Size::new(f32::INFINITY, 30.0)),
        &mut layout_ctx,
    );

    assert!(size.width.is_finite());
    assert_eq!(size.width, 500.0);
    assert_eq!(size.height, 30.0);
    assert_eq!(element.viewport_size(), Size::new(500.0, 30.0));
    assert_eq!(element.content_size(), Size::new(500.0, 30.0));
}

#[test]
fn horizontal_scroll_view_scrolls_and_clamps() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::horizontal(RectView::new().fill(Color::RED).size(500.0, 30.0));
    let mut element = view.build(&mut build_ctx);

    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 30.0)),
        &mut layout_ctx,
    );
    assert_eq!(size, Size::new(100.0, 30.0));

    let result = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: -75.0, y: 0.0 },
            x: 50.0,
            y: 15.0,
            timestamp: EventTimestamp::now(),
        },
        Rect::from_xywh(0.0, 0.0, 100.0, 30.0),
    );

    assert!(result.is_handled());
    assert_eq!(element.scroll_offset().x, 75.0);

    element.set_scroll_offset(ScrollOffset::new(900.0, 0.0));
    assert_eq!(element.scroll_offset().x, 400.0);
}

#[test]
fn horizontal_scroll_view_ignores_wrong_axis_scroll() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::horizontal(RectView::new().fill(Color::RED).size(500.0, 30.0));
    let mut element = view.build(&mut build_ctx);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 30.0)),
        &mut layout_ctx,
    );

    let result = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -75.0 },
            x: 50.0,
            y: 15.0,
            timestamp: EventTimestamp::now(),
        },
        Rect::from_xywh(0.0, 0.0, 100.0, 30.0),
    );

    assert!(result.is_ignored());
    assert_eq!(element.scroll_offset(), ScrollOffset::ZERO);
}

#[test]
fn horizontal_scroll_view_cross_axis_fallback_uses_vertical_wheel_delta() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::horizontal(RectView::new().fill(Color::RED).size(500.0, 30.0))
        .wheel_behavior(ScrollWheelBehavior::CrossAxisFallback);
    let mut element = view.build(&mut build_ctx);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 30.0)),
        &mut layout_ctx,
    );

    let result = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -75.0 },
            x: 50.0,
            y: 15.0,
            timestamp: EventTimestamp::now(),
        },
        Rect::from_xywh(0.0, 0.0, 100.0, 30.0),
    );

    assert!(result.is_handled());
    assert_eq!(element.scroll_offset().x, 75.0);
}

#[test]
fn horizontal_scroll_view_ignores_scroll_when_content_fits() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::horizontal(RectView::new().fill(Color::RED).size(80.0, 30.0));
    let mut element = view.build(&mut build_ctx);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 30.0)),
        &mut layout_ctx,
    );

    let result = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: -75.0, y: 0.0 },
            x: 50.0,
            y: 15.0,
            timestamp: EventTimestamp::now(),
        },
        Rect::from_xywh(0.0, 0.0, 100.0, 30.0),
    );

    assert!(result.is_ignored());
    assert_eq!(element.scroll_offset(), ScrollOffset::ZERO);
}
