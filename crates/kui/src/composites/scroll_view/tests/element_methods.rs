//! ScrollViewElement scroll API + hidden-scrollbar primitive tests.

use super::support::*;

fn laid_out_scroll_element(
    direction: ScrollDirection,
    content_size: Size,
    viewport_size: Size,
    visibility: ScrollbarVisibility,
) -> ScrollViewElement {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element =
        ScrollView::new(RectView::new().size(content_size.width, content_size.height))
            .direction(direction)
            .scrollbar_visibility(visibility)
            .build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(viewport_size),
        &mut layout_ctx,
    );
    element
}

#[test]
fn hidden_scrollbars_do_not_render_track_primitives() {
    let element = laid_out_scroll_element(
        ScrollDirection::Horizontal,
        Size::new(500.0, 30.0),
        Size::new(100.0, 30.0),
        ScrollbarVisibility::Hidden,
    );

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, Size::new(100.0, 30.0));

    assert!(render_ctx.primitives().is_empty());
}

#[test]
fn test_scroll_element_scroll_methods() {
    let mut element = laid_out_scroll_element(
        ScrollDirection::Both,
        Size::new(500.0, 1_000.0),
        Size::new(300.0, 400.0),
        ScrollbarVisibility::Hidden,
    );

    // Test set_scroll_offset
    element.set_scroll_offset(ScrollOffset::new(50.0, 100.0));
    assert_eq!(element.scroll_offset.x, 50.0);
    assert_eq!(element.scroll_offset.y, 100.0);

    // Test scroll_to_top
    element.scroll_to_top();
    assert_eq!(element.scroll_offset.y, 0.0);

    // Test scroll_to_bottom
    element.scroll_to_bottom();
    assert_eq!(element.scroll_offset.y, 600.0); // 1000 - 400
}

#[test]
fn test_scroll_element_clamp() {
    let mut element = laid_out_scroll_element(
        ScrollDirection::Both,
        Size::new(500.0, 1_000.0),
        Size::new(300.0, 400.0),
        ScrollbarVisibility::Hidden,
    );

    // Try to scroll beyond bounds
    element.set_scroll_offset(ScrollOffset::new(-100.0, 2000.0));

    assert_eq!(element.scroll_offset.x, 0.0); // clamped to 0
    assert_eq!(element.scroll_offset.y, 600.0); // clamped to max
}

#[test]
fn test_scroll_element_scroll_event() {
    let mut element = laid_out_scroll_element(
        ScrollDirection::Vertical,
        Size::new(300.0, 1_000.0),
        Size::new(300.0, 400.0),
        ScrollbarVisibility::Hidden,
    );

    let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 400.0);

    // Scroll down
    let result = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &PointerSignalEvent::Scroll {
            delta: ScrollDelta::Lines { x: 0.0, y: -3.0 },
            x: 100.0,
            y: 100.0,
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );

    assert!(result.is_handled());
    assert!(element.scroll_offset.y > 0.0);
}

#[test]
fn test_scroll_element_getters() {
    let element = laid_out_scroll_element(
        ScrollDirection::Both,
        Size::new(500.0, 1_000.0),
        Size::new(300.0, 400.0),
        ScrollbarVisibility::Hidden,
    );

    assert_eq!(element.content_size(), Size::new(500.0, 1000.0));
    assert_eq!(element.viewport_size(), Size::new(300.0, 400.0));
    assert_eq!(element.scroll_offset(), ScrollOffset::ZERO);
}
