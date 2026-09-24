//! Hover / press / click / disabled event tests + render variants.

use super::support::*;

#[test]
fn test_button_element_hover_events() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let button = Button::text("Test");
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    assert!(!element.is_hovered());

    // Hover is tracked via MouseMoved, not PointerEntered
    element.on_event(
        &InputEvent::MouseMoved {
            x: 50.0,
            y: 20.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.is_hovered());

    // Move outside bounds
    element.on_event(
        &InputEvent::MouseMoved {
            x: 150.0,
            y: 20.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_hovered());

    // MouseLeft also clears hover
    element.on_event(
        &InputEvent::MouseMoved {
            x: 50.0,
            y: 20.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.is_hovered());
    element.on_event(
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_hovered());
}

#[test]
fn button_press_submits_session_with_pointer_id_and_holder() {
    // Architectural contract: pressing a button submits a `PointerSession`
    // tagged with the button's element id and the left mouse pointer.
    // The release branch on the element is gone; the session's `on_end`
    // owns activation. This test pins that wiring.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = Button::text("Click").build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    let (outcome, session) = TestButtonPress::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 50.0,
            y: 20.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );

    assert!(outcome.is_captured());
    assert_eq!(session.session.holder, element.id);
    assert_eq!(
        session.session.pointer,
        crate::gesture::PointerId::mouse_button(crate::input::MouseButton::Left)
    );
    session.end(
        &mut element,
        bounds,
        Point::new(50.0, 20.0),
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn test_button_element_click() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let clicked = Arc::new(AtomicU32::new(0));
    let clicked_clone = clicked.clone();

    let button = Button::text("Test").on_click(move || {
        clicked_clone.fetch_add(1, Ordering::SeqCst);
    });
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    // Press submits a session and flips `pressed`.
    let (_, session) = TestButtonPress::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 50.0,
            y: 20.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    assert!(element.is_pressed());

    // Session end inside bounds fires on_click and clears `pressed`.
    session.end(
        &mut element,
        bounds,
        Point::new(50.0, 20.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_pressed());
    assert_eq!(clicked.load(Ordering::SeqCst), 1);
}

#[test]
fn test_button_element_disabled_ignores_events() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let clicked = Arc::new(AtomicU32::new(0));
    let clicked_clone = clicked.clone();

    let button = Button::text("Test").disabled(true).on_click(move || {
        clicked_clone.fetch_add(1, Ordering::SeqCst);
    });
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    // Disabled button ignores all events
    let result = element.on_event(
        &InputEvent::MouseMoved {
            x: 50.0,
            y: 20.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(result.is_ignored());
    assert!(!element.is_hovered());
}

#[test]
fn test_button_style_default() {
    let style = ButtonStyle::default();
    assert_eq!(style.corner_radius, 6.0);
    assert_eq!(style.shape, ButtonShape::Rounded);
    // Default rung — `ControlSize::Regular` (Bootstrap/Material standard).
    // Opt down to compact via `.control_size(Small)` or `Mini`.
    assert_eq!(style.min_size.width, 60.0);
    assert_eq!(style.min_size.height, 32.0);
    assert_eq!(style.font_size, 14.0);
    assert_eq!(style.padding, EdgeInsets::symmetric(16.0, 8.0));
    assert_eq!(style.width_sizing, ButtonAxisSizing::Content);
    assert_eq!(style.height_sizing, ButtonAxisSizing::Content);
    assert_eq!(style.focus_ring_offset, 2.0);
    assert_eq!(style.focus_shadows.len(), 1);
    assert!(style.focus_keyline.is_none());
}

#[test]
fn test_button_style_builder() {
    let style = ButtonStyle::new()
        .background(Color::RED)
        .background_hovered(Color::GREEN)
        .background_pressed(Color::BLUE)
        .text_color(Color::WHITE)
        .focus_ring(Stroke::new(Color::GREEN, 3.0))
        .focus_ring_offset(4.0)
        .focus_shadow(Shadow::ring(2.0, Color::CYAN))
        .focus_shadows(vec![Shadow::ring(5.0, Color::BLUE)])
        .focus_keyline(Some(Stroke::new(Color::WHITE, 1.0)))
        .corner_radius(12.0)
        .shape(ButtonShape::Capsule)
        .padding(EdgeInsets::all(20.0))
        .min_size(Size::new(100.0, 50.0))
        .font_size(18.0)
        .width_sizing(ButtonAxisSizing::FillParent)
        .height_sizing(ButtonAxisSizing::Fixed(44.0));

    assert_eq!(style.background, Color::RED);
    assert_eq!(style.background_hovered, Color::GREEN);
    assert_eq!(style.background_pressed, Color::BLUE);
    assert_eq!(style.text_color, Color::WHITE);
    assert_eq!(style.focus_ring, Stroke::new(Color::GREEN, 3.0));
    assert_eq!(style.focus_ring_offset, 4.0);
    assert_eq!(style.focus_shadows, vec![Shadow::ring(5.0, Color::BLUE)]);
    assert_eq!(style.focus_keyline, Some(Stroke::new(Color::WHITE, 1.0)));
    assert_eq!(style.corner_radius, 12.0);
    assert_eq!(style.shape, ButtonShape::Capsule);
    assert_eq!(style.padding, EdgeInsets::all(20.0));
    assert_eq!(style.min_size, Size::new(100.0, 50.0));
    assert_eq!(style.font_size, 18.0);
    assert_eq!(style.width_sizing, ButtonAxisSizing::FillParent);
    assert_eq!(style.height_sizing, ButtonAxisSizing::Fixed(44.0));
}

#[test]
fn test_button_style_sizing_shortcuts() {
    let style = ButtonStyle::new()
        .fill_width()
        .fill_height()
        .fixed_width(140.0)
        .fixed_height(42.0)
        .fill();

    assert_eq!(style.width_sizing, ButtonAxisSizing::FillParent);
    assert_eq!(style.height_sizing, ButtonAxisSizing::FillParent);

    let fixed = ButtonStyle::new().fixed_size(120.0, 34.0);
    assert_eq!(fixed.width_sizing, ButtonAxisSizing::Fixed(120.0));
    assert_eq!(fixed.height_sizing, ButtonAxisSizing::Fixed(34.0));
}

#[test]
fn test_button_style_control_size_presets() {
    let mini = ButtonStyle::new().control_size(ControlSize::Mini);
    assert_eq!(mini.padding, EdgeInsets::symmetric(8.0, 4.0));
    assert_eq!(mini.min_size, Size::new(40.0, 24.0));
    assert_eq!(mini.font_size, 11.0);

    let small = ButtonStyle::new().control_size(ControlSize::Small);
    assert_eq!(small.padding, EdgeInsets::symmetric(10.0, 6.0));
    assert_eq!(small.min_size, Size::new(50.0, 28.0));
    assert_eq!(small.font_size, 12.0);

    let regular = ButtonStyle::new().control_size(ControlSize::Regular);
    assert_eq!(regular.padding, EdgeInsets::symmetric(16.0, 8.0));
    assert_eq!(regular.min_size, Size::new(60.0, 32.0));
    assert_eq!(regular.font_size, 14.0);

    let large = ButtonStyle::new().control_size(ControlSize::Large);
    assert_eq!(large.padding, EdgeInsets::symmetric(20.0, 10.0));
    assert_eq!(large.min_size, Size::new(76.0, 40.0));
    assert_eq!(large.font_size, 16.0);
}

#[test]
fn test_button_builder_sizing_shortcuts() {
    let button = Button::text("Resize")
        .control_size(ControlSize::Small)
        .shape(ButtonShape::Rectangle)
        .fill_width()
        .fill_height()
        .fill()
        .fixed_width(140.0)
        .fixed_height(42.0)
        .fixed_size(120.0, 34.0);

    assert_eq!(button.style.shape, ButtonShape::Rectangle);
    assert_eq!(button.style.padding, EdgeInsets::symmetric(10.0, 6.0));
    assert_eq!(button.style.width_sizing, ButtonAxisSizing::Fixed(120.0));
    assert_eq!(button.style.height_sizing, ButtonAxisSizing::Fixed(34.0));
}

#[test]
fn test_button_layout_fill_width_uses_parent_proposal() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Fill").fill_width();
    let mut element = button.build(&mut ctx);
    let size = element.layout(
        BoxConstraints::loose(Size::new(240.0, 80.0)),
        &mut layout_ctx,
    );

    assert_eq!(size.width, 240.0);
    assert!(size.height >= 32.0);
}

#[test]
fn test_button_layout_fill_width_without_constraint_uses_intrinsic_size() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Intrinsic").fill_width();
    let mut element = button.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    assert!(size.width.is_finite());
    assert!(size.width >= 60.0);
}

#[test]
fn test_button_layout_fixed_size_is_clamped_by_parent() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Fixed").fixed_size(300.0, 80.0);
    let mut element = button.build(&mut ctx);
    let size = element.layout(
        BoxConstraints::loose(Size::new(120.0, 40.0)),
        &mut layout_ctx,
    );

    assert_eq!(size.width, 120.0);
    assert_eq!(size.height, 40.0);
}

#[test]
fn test_button_render_shape_variants() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let capsule = Button::text("Capsule").shape(ButtonShape::Capsule);
    let capsule_element = capsule.build(&mut ctx);
    let mut capsule_render = RenderContext::new();
    capsule_element.render(&mut capsule_render, Size::new(100.0, 40.0));
    let capsule_primitives = capsule_render.into_primitives();
    let capsule_rect = capsule_primitives
        .iter()
        .find_map(|prim| match prim {
            Primitive::Rect(rect) => Some(rect),
            _ => None,
        })
        .expect("capsule button should render a background rect");
    assert_eq!(capsule_rect.corner_radii, CornerRadii::all(20.0));

    let rectangle = Button::text("Rect").shape(ButtonShape::Rectangle);
    let rectangle_element = rectangle.build(&mut ctx);
    let mut rectangle_render = RenderContext::new();
    rectangle_element.render(&mut rectangle_render, Size::new(80.0, 32.0));
    let rectangle_primitives = rectangle_render.into_primitives();
    let rectangle_rect = rectangle_primitives
        .iter()
        .find_map(|prim| match prim {
            Primitive::Rect(rect) => Some(rect),
            _ => None,
        })
        .expect("rectangle button should render a background rect");
    assert_eq!(rectangle_rect.corner_radii, CornerRadii::ZERO);
}
