//! Layout / padding / content-positioning tests.

use super::support::*;

#[test]
fn test_button_element_layout() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Test");
    let mut element = button.build(&mut ctx);

    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    assert!(size.width >= 60.0); // min_size (Regular default)
    assert!(size.height >= 32.0); // min_size (Regular default)
}

#[test]
fn generic_button_centers_child_inside_padded_content_rect() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let button = Button::new(RectView::new().size(20.0, 10.0))
        .accessibility_label("Small")
        .fixed_size(100.0, 40.0)
        .style(
            ButtonStyle::default()
                .padding(EdgeInsets::symmetric(10.0, 5.0))
                .fixed_size(100.0, 40.0),
        );
    let mut element = button.build(&mut build_ctx);

    // layout-v2: single-pass `layout` both measures and positions the child;
    // the child's LOCAL bounds are read back directly afterward.
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 40.0)),
        &mut layout_ctx,
    );

    assert_eq!(
        element.child_bounds[0],
        Rect::from_xywh(40.0, 15.0, 20.0, 10.0)
    );
}

#[test]
fn text_button_content_uses_full_padded_height_for_vertical_centering() {
    let primitives = render_button(
        Button::text("Center").style(
            ButtonStyle::default()
                .padding(EdgeInsets::symmetric(10.0, 5.0))
                .fixed_size(100.0, 40.0),
        ),
    );

    let text = find_text_primitive(&primitives).expect("button should render text content");

    // C1 Phase 5(Text): position is in LOCAL CSS points; transform carries
    // the button's (10, 5) padding offset. `world_position()` resolves.
    assert_eq!(text.world_position(), Point::new(10.0, 5.0));
    assert_eq!(text.max_width, Some(80.0));
    assert_eq!(text.bounds_height, Some(30.0));
    assert_eq!(text.style.align, Align2::CENTER_CENTER);
}

#[test]
fn constrained_text_button_gives_label_the_content_rect() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = ButtonStyle::default()
        .padding(EdgeInsets::symmetric(12.0, 6.0))
        .fixed_size(96.0, 32.0);
    let mut element = Button::text("Retry Secure Storage")
        .style(style)
        .build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions the child, so the explicit
    // `layout_children` pass is gone; child bounds are read directly.
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    assert_eq!(size, Size::new(96.0, 32.0));
    assert_eq!(
        element.child_bounds[0],
        Rect::from_xywh(12.0, 6.0, 72.0, 20.0)
    );

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);
    let primitives = render_ctx.into_primitives();
    let text = find_text_primitive(&primitives).expect("button should render text content");

    assert_eq!(text.max_width, Some(72.0));
    assert_eq!(text.bounds_height, Some(20.0));
    assert_eq!(text.style.shape.overflow, TextOverflow::Ellipsis);
}

#[test]
fn warning_like_hstack_keeps_retry_button_text_bounded() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = ButtonStyle::default()
        .padding(EdgeInsets::symmetric(12.0, 6.0))
        .fixed_size(96.0, 32.0);
    let view = HStack::new((
        Spacer::default(),
        Button::text("Retry Secure Storage").style(style),
    ));
    let mut element = view.build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions the HStack's children, so the
    // child bounds are available via `cached_child_bounds` right after layout.
    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(180.0, 44.0)),
        &mut layout_ctx,
    );

    let child_bounds = Element::cached_child_bounds(&element);
    assert_eq!(child_bounds.len(), 2);
    assert!(child_bounds[1].right() <= 180.0);
    assert_eq!(child_bounds[1].width(), 96.0);

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);
    let primitives = render_ctx.into_primitives();
    let text = find_text_primitive(&primitives).expect("button should render text content");

    assert_eq!(text.max_width, Some(72.0));
    assert_eq!(text.style.shape.max_lines, 1);
    assert_eq!(text.style.shape.overflow, TextOverflow::Ellipsis);
}

#[test]
fn label_button_content_uses_full_padded_height_for_vertical_centering() {
    let primitives = render_button(
        Button::new(
            Label::new("Add")
                .leading_icon(test_icon())
                .spacing(4.0)
                .icon_size(12.0),
        )
        .accessibility_label("Add")
        .style(
            ButtonStyle::default()
                .padding(EdgeInsets::symmetric(10.0, 5.0))
                .fixed_size(100.0, 40.0),
        ),
    );

    let text = find_text_primitive(&primitives).expect("label button should render text content");

    assert_eq!(text.bounds_height, Some(30.0));
    assert_eq!(text.style.align, Align2::CENTER_CENTER);
}

#[test]
fn explicit_text_content_alignment_is_not_overridden_by_button() {
    let primitives = render_button(
        Button::new(TextView::new("Top").align(Align2::LEFT_TOP))
            .accessibility_label("Top")
            .style(
                ButtonStyle::default()
                    .padding(EdgeInsets::symmetric(10.0, 5.0))
                    .fixed_size(100.0, 40.0),
            ),
    );

    let text = find_text_primitive(&primitives).expect("button should render text content");

    assert_eq!(text.bounds_height, Some(30.0));
    assert_eq!(text.style.align, Align2::LEFT_TOP);
}

#[test]
fn label_lays_out_leading_and_trailing_icons_with_text() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let icon = test_icon();
    let label = Label::new("Run")
        .leading_icon(Arc::clone(&icon))
        .trailing_icon(icon)
        .spacing(4.0)
        .icon_size(12.0);
    let mut element = label.build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions the label's icon/text row;
    // child bounds are read directly afterward (no `layout_children` pass).
    let _ = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    assert_eq!(element.children.len(), 3);
    assert_eq!(element.child_bounds[0].size, Size::new(12.0, 12.0));
    assert_eq!(element.child_bounds[1].origin.x, 16.0);
    assert_eq!(element.child_bounds[2].size, Size::new(12.0, 12.0));
}

#[test]
fn button_text_content_inherits_foreground_and_font_size() {
    let primitives = render_button(Button::text("Tinted").style(ButtonStyle {
        text_color: Color::RED,
        font_size: 18.0,
        ..ButtonStyle::default()
    }));

    let text = find_text_primitive(&primitives).expect("button should render text content");
    assert_eq!(text.style.color, Color::RED);
    assert_eq!(text.style.font_size, 18.0);
}

#[test]
fn explicit_text_content_color_is_not_overridden_by_button_foreground() {
    let primitives = render_button(
        Button::new(TextView::new("Explicit").color(Color::GREEN))
            .accessibility_label("Explicit")
            .style(ButtonStyle {
                text_color: Color::RED,
                ..ButtonStyle::default()
            }),
    );

    let text = find_text_primitive(&primitives).expect("button should render text content");
    assert_eq!(text.style.color, Color::GREEN);
}

#[test]
fn button_icon_content_inherits_foreground_palette() {
    let primitives = render_button(
        Button::new(SymbolView::new(test_icon()).size(12.0, 12.0))
            .accessibility_label("Icon")
            .style(ButtonStyle {
                text_color: Color::BLUE,
                ..ButtonStyle::default()
            }),
    );

    // Monochrome SymbolView with a single-color palette routes through the
    // rasterize-to-texture cache; the inherited foreground appears as the
    // composite-time tint instead of a per-path fill.
    let graphic = find_static_graphic_primitive(&primitives)
        .expect("button should render icon as static graphic with composite tint");
    assert_eq!(graphic.tint, Some(Color::BLUE));
}

#[test]
fn disabled_button_dims_child_content() {
    let primitives = render_button(
        Button::text("Disabled")
            .style(ButtonStyle {
                text_color: Color::RED,
                ..ButtonStyle::default()
            })
            .disabled(true),
    );

    let text = find_text_primitive(&primitives).expect("button should render text content");
    assert_eq!(text.style.color, Color::rgba(255, 0, 0, 127));
}

#[test]
fn button_is_semantic_boundary_but_keeps_child_for_lifecycle_traversal() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let button = Button::new(TextView::new("Visual")).accessibility_label("Action");
    let element = button.build(&mut build_ctx);

    assert!(Accessible::is_semantic_boundary(&element));
    assert_eq!(Element::children(&element).len(), 1);
    assert_eq!(
        Accessible::accessibility(&element)
            .and_then(|node| node.name)
            .as_deref(),
        Some("Action")
    );
}

#[test]
fn fixed_height_button_centers_taller_than_content_child() {
    // Reproduces the zoom row: a 100x30 child (stand-in for the padded HStack)
    // taller than the 18px content box (34 - 16px default padding) in a
    // fixed_height(34) button must straddle the frame symmetrically — centerY 17,
    // not top-pinned at y=8 overflowing the bottom.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::new(RectView::new().size(100.0, 30.0))
        .accessibility_label("Tall row")
        .style(ButtonStyle::default().fixed_height(34.0));
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(0.0, 0.0), Size::new(120.0, f32::INFINITY)),
        &mut layout_ctx,
    );
    assert_eq!(size.height, 34.0);
    let child = element.child_bounds[0];
    let child_center_y = child.origin.y + child.size.height * 0.5;
    assert!(
        (child_center_y - 17.0).abs() < 0.01,
        "child should be vertically centered (centerY 17 in a 34px frame), got origin.y={}, h={}, centerY={}",
        child.origin.y,
        child.size.height,
        child_center_y
    );
    // The over-tall child must straddle symmetrically: origin.y == (H - h) / 2,
    // i.e. 8 + (18 - 30) / 2 = 2. Both top and bottom overflow equal -2px.
    assert!(
        (child.origin.y - 2.0).abs() < 0.01,
        "child origin.y should be ~2.0 (symmetric straddle), got {}",
        child.origin.y
    );
    let top_overflow = child.origin.y;
    let bottom_overflow = size.height - (child.origin.y + child.size.height);
    assert!(
        (top_overflow - bottom_overflow).abs() < 0.01,
        "top overflow ({}) and bottom overflow ({}) should be equal (symmetric straddle)",
        top_overflow,
        bottom_overflow
    );
}

#[test]
fn fixed_height_text_button_fills_declared_height() {
    // A Content-sized button treats a tall proposal as a ceiling and collapses
    // to the label's intrinsic height; a Fixed-height button resolves to its
    // declared height and gives the Text label the full content box to center
    // within. The date-picker footer buttons rely on this — they size via Fixed
    // height, NOT an external frame_height (which the button ceilings, leaving
    // the short button top-pinned in the frame slot).
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("OK")
        .style(
            ButtonStyle::default()
                .padding(EdgeInsets::symmetric(12.0, 0.0))
                .min_size(Size::ZERO),
        )
        .fixed_height(28.0);
    let mut element = button.build(&mut build_ctx);

    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    assert!(
        (size.height - 28.0).abs() < 0.5,
        "fixed-height button should resolve to 28px, got {}",
        size.height,
    );
    // Vertical padding is 0, so the Text child gets the full 28px content box
    // and centers its glyphs across it.
    assert!(
        (element.child_bounds[0].size.height - 28.0).abs() < 0.5,
        "text child should receive the full 28px box, got {}",
        element.child_bounds[0].size.height,
    );
}
