//! Builder / theming / secure-field tests.

use super::support::*;

#[test]
fn text_field_new_uses_binding() {
    let binding = test_binding("hello");
    let field = TextField::new(binding.clone()).placeholder("Email");
    assert_eq!(field.value.unwrap_get(), "hello");
    assert_eq!(field.placeholder, "Email");
}

#[test]
fn text_field_uses_control_theme_defaults() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let element = TextField::new(test_binding("hello")).build(&mut ctx);

    assert_eq!(element.style.background, Color::RED);
}

#[test]
fn explicit_text_field_style_overrides_control_theme() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let style = TextFieldStyle {
        background: Color::BLUE,
        ..TextFieldStyle::default()
    };

    let element = TextField::new(test_binding("hello"))
        .style(style)
        .build(&mut ctx);

    assert_eq!(element.style.background, Color::BLUE);
}

#[test]
fn secure_text_field_layout_uses_basic_shaping_to_avoid_ligatures() {
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("hunter2"))
        .secure(true)
        .build(&mut build_ctx);

    element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    assert_eq!(element.text_style.shape.shaping, TextShaping::Basic);
}

#[test]
fn non_secure_text_field_layout_keeps_advanced_shaping() {
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("hello")).build(&mut build_ctx);

    element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    assert_eq!(element.text_style.shape.shaping, TextShaping::Advanced);
}

#[test]
fn display_text_masks_secure_values() {
    assert_eq!(display_text("secret", true), "******");
    assert_eq!(display_text("e\u{301}👨‍👩‍👧‍👦", true), "**");
    assert_eq!(display_text("secret", false), "secret");
}

#[test]
fn secure_field_defaults_to_masked_and_can_reveal_via_method() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("hunter2"))
        .secure(true)
        .build(&mut ctx);

    assert!(!element.is_password_revealed());
    assert_eq!(element.display_text(), "*******");

    assert!(element.toggle_password_reveal());
    assert!(element.is_password_revealed());
    assert_eq!(element.display_text(), "hunter2");

    assert!(element.toggle_password_reveal());
    assert!(!element.is_password_revealed());
    assert_eq!(element.display_text(), "*******");
}

#[test]
fn toggle_reveal_is_a_no_op_for_non_secure_fields() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("plain")).build(&mut ctx);

    assert!(!element.toggle_password_reveal());
    assert!(!element.is_password_revealed());
    assert_eq!(element.display_text(), "plain");
}

#[test]
fn click_on_reveal_button_toggles_password_visibility() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("hunter2"))
        .secure(true)
        .build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::tight(Size::new(220.0, 34.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);
    let reveal = element
        .reveal_button_bounds(size)
        .expect("secure field should expose a reveal button");

    let click_x = reveal.left() + reveal.width() * 0.5;
    let click_y = reveal.top() + reveal.height() * 0.5;
    let result = element.on_event(
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: bounds.left() + click_x,
            y: bounds.top() + click_y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    assert_eq!(result, EventOutcome::layout());
    assert!(element.is_password_revealed());
}

#[test]
fn click_left_of_reveal_button_still_positions_caret() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("hunter2"))
        .secure(true)
        .build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::tight(Size::new(220.0, 34.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);

    let press_x = bounds.left() + element.style.padding.left + 1.0;
    let (result, session) = TestSelectionDrag::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: press_x,
            y: bounds.top() + size.height * 0.5,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );

    assert_eq!(result.capture_target(), Some(element.id));
    assert!(!element.is_password_revealed());
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn reveal_button_is_absent_for_non_secure_or_disabled_fields() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let plain = TextField::new(test_binding("hi")).build(&mut ctx);
    assert!(plain.reveal_button_bounds(Size::new(220.0, 34.0)).is_none());

    let disabled_secure = TextField::new(test_binding("hunter2"))
        .secure(true)
        .disabled(true)
        .build(&mut ctx);
    assert!(
        disabled_secure
            .reveal_button_bounds(Size::new(220.0, 34.0))
            .is_none()
    );

    let secure = TextField::new(test_binding("hunter2"))
        .secure(true)
        .build(&mut ctx);
    assert!(
        secure
            .reveal_button_bounds(Size::new(220.0, 34.0))
            .is_some()
    );
}

#[test]
fn content_width_reserves_space_for_reveal_button_when_secure() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let plain = TextField::new(test_binding("")).build(&mut ctx);
    let secure = TextField::new(test_binding(""))
        .secure(true)
        .build(&mut ctx);
    let size = Size::new(220.0, 34.0);

    let plain_width = plain.content_width_for_size(size);
    let secure_width = secure.content_width_for_size(size);

    assert!(secure_width < plain_width);
    assert!((plain_width - secure_width - REVEAL_BUTTON_WIDTH - REVEAL_BUTTON_GAP).abs() < 0.01);
}

#[test]
fn hidden_secure_field_renders_bootstrap_open_eye_icon() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("hunter2"))
        .secure(true)
        .build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::tight(Size::new(220.0, 34.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);
    let primitives = render_ctx.into_primitives();

    let icon_path_colors = filled_path_colors(&primitives);
    assert_eq!(
        icon_path_colors.len(),
        2,
        "Bootstrap eye-fill should render as its two filled SVG paths",
    );
    assert!(
        icon_path_colors
            .iter()
            .all(|color| *color == element.style.placeholder_color),
        "hidden password reveal affordance should use placeholder tint",
    );
    assert_eq!(
        primitive_kind_counts(&primitives),
        (0, 0),
        "Bootstrap icon should replace the old circle/line approximation",
    );
}

#[test]
fn revealed_secure_field_renders_bootstrap_eye_slash_icon() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("hunter2"))
        .secure(true)
        .build(&mut build_ctx);
    assert!(element.toggle_password_reveal());

    let size = element.layout(
        BoxConstraints::tight(Size::new(220.0, 34.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);
    let primitives = render_ctx.into_primitives();

    let icon_path_colors = filled_path_colors(&primitives);
    assert_eq!(
        icon_path_colors.len(),
        2,
        "Bootstrap eye-slash-fill should render as its two filled SVG paths",
    );
    assert!(
        icon_path_colors
            .iter()
            .all(|color| *color == element.style.text_color),
        "revealed password hide affordance should use text tint",
    );
    assert_eq!(
        primitive_kind_counts(&primitives),
        (0, 0),
        "Bootstrap icon should replace the old pupil circle and slash line",
    );
}

#[test]
fn rebuild_resets_reveal_when_secure_turns_off() {
    let binding = test_binding("hunter2");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let secure_view = TextField::new(binding.clone()).secure(true);
    let mut element = secure_view.build(&mut ctx);
    element.toggle_password_reveal();
    assert!(element.is_password_revealed());

    let plain_view = TextField::new(binding);
    plain_view.rebuild(&mut element, &mut ctx);
    assert!(!element.is_password_revealed());
}

#[test]
fn reveal_after_typing_keeps_caret_positioned_at_actual_grapheme() {
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let binding = test_binding("hunter2");
    let mut element = TextField::new(binding).secure(true).build(&mut build_ctx);
    focus(&element);

    element.layout(
        BoxConstraints::tight(Size::new(240.0, 34.0)),
        &mut layout_ctx,
    );
    // Caret defaults to end-of-text (grapheme count = 7).
    assert_eq!(element.caret_index, 7);

    // layout-v2: a direct `element.layout(..)` call bypasses the owner's
    // per-child memo (that memo is only consulted via `LayoutCtx::layout_child`),
    // so this second pass fully re-runs and recomputes caret_offsets against
    // the now-revealed text.
    element.toggle_password_reveal();
    element.layout(
        BoxConstraints::tight(Size::new(240.0, 34.0)),
        &mut layout_ctx,
    );

    // Caret index doesn't change, but caret_offsets are recomputed against
    // the actual ("hunter2") text now and should produce 8 entries.
    assert_eq!(element.caret_index, 7);
    assert_eq!(element.caret_offsets.len(), 8);
}

#[test]
fn build_preserves_current_value_and_secure_display() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = TextField::new(test_binding("secret"))
        .secure(true)
        .build(&mut ctx);

    assert_eq!(element.display_text(), "******");
    assert!(!element.is_focused());
}

#[test]
fn rebuild_reports_layout_change_when_binding_value_changes() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let view = TextField::new(binding.clone()).placeholder("Email");
    let mut element = view.build(&mut ctx);

    assert!(!view.rebuild(&mut element, &mut ctx));

    binding.set("a".to_string());
    let next_view = TextField::new(binding).placeholder("Email");

    assert!(next_view.rebuild(&mut element, &mut ctx));
    assert_eq!(element.last_value, "a");
}
