//! Builder + style + theming + accessibility tests.

use super::support::*;

#[test]
fn custom_style_inherits_theme_sizing_for_unset_fields() {
    // Architectural contract: `.style(custom)` does NOT bypass the theme.
    // Custom styles merge with the theme via the selective-override
    // pattern against `ButtonStyle::default()`. Any field the user did
    // NOT explicitly change in their custom style flows in from the
    // installed `KuiControlTheme`.
    //
    // Without this, custom styles in client-app (and every other app)
    // freeze at whatever sizing they happened to encode the day they
    // were written, defeating the whole point of having a theme.
    let env = slim_sizing_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Custom style: only colors are explicitly set. Sizing fields are
    // left at the framework baseline so the theme should win.
    let custom = ButtonStyle::new()
        .background(Color::RED)
        .background_hovered(Color::GREEN);

    let button = Button::text("Hi").style(custom);
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    // Theme says min_size height is 22; the button must inherit it.
    assert!(
        (size.height - 22.0).abs() < 0.5,
        "custom style without explicit sizing should inherit theme's 22px height, got {}",
        size.height
    );
}

#[test]
fn test_button_new() {
    let button = Button::text("Click");
    assert_eq!(button.accessibility_label.as_deref(), Some("Click"));
    assert!(button.on_click.is_none());
    assert!(!button.disabled);
}

#[test]
fn custom_content_button_has_no_automatic_accessibility_label() {
    let button = Button::new(TextView::new("Custom"));
    assert!(button.accessibility_label.is_none());

    let button = button.accessibility_label("Custom action");
    assert_eq!(button.accessibility_label.as_deref(), Some("Custom action"));
}

#[test]
fn text_button_uses_single_line_ellipsis_policy() {
    let button = Button::text("Retry Secure Storage");
    assert_eq!(
        button.accessibility_label.as_deref(),
        Some("Retry Secure Storage")
    );

    let primitives = render_button(button.style(ButtonStyle::default().fixed_size(96.0, 32.0)));
    let text = find_text_primitive(&primitives).expect("button should render text content");

    assert_eq!(&text.content[..], "Retry Secure Storage");
    assert_eq!(text.style.shape.max_lines, 1);
    assert_eq!(text.style.shape.overflow, TextOverflow::Ellipsis);
}

#[test]
fn custom_text_content_keeps_default_overflow_policy() {
    let primitives = render_button(
        Button::new(TextView::new("Retry Secure Storage"))
            .accessibility_label("Retry Secure Storage")
            .style(ButtonStyle::default().fixed_size(96.0, 32.0)),
    );
    let text = find_text_primitive(&primitives).expect("button should render text content");

    assert_eq!(text.style.shape.max_lines, 0);
    assert_eq!(text.style.shape.overflow, TextOverflow::Clip);
}

#[test]
fn test_button_on_click() {
    let clicked = Arc::new(AtomicU32::new(0));
    let clicked_clone = clicked.clone();

    let button = Button::text("Click").on_click(move || {
        clicked_clone.fetch_add(1, Ordering::SeqCst);
    });

    assert!(button.on_click.is_some());
}

#[test]
fn test_button_style() {
    let style = ButtonStyle::new().corner_radius(10.0);
    let button = Button::text("Click").style(style);
    assert_eq!(button.style.corner_radius, 10.0);
}

// ── State-dependent borders (border / border_hovered / border_pressed) ──────

/// Collect the stroke colors of every rect primitive, recursing into groups.
fn rect_stroke_colors(primitives: &[Primitive]) -> Vec<Color> {
    let mut out = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Rect(rect) => {
                if let Some(stroke) = &rect.stroke {
                    out.push(stroke.color);
                }
            }
            Primitive::Group(group) => out.extend(rect_stroke_colors(&group.primitives)),
            _ => {}
        }
    }
    out
}

#[test]
fn border_builders_carry_into_style() {
    let style = ButtonStyle::new()
        .border(crate::style::Stroke::new(Color::RED, 1.0))
        .border_hovered(crate::style::Stroke::new(Color::GREEN, 2.0))
        .border_pressed(crate::style::Stroke::new(Color::BLUE, 3.0));
    assert_eq!(style.border.map(|s| s.color), Some(Color::RED));
    assert_eq!(style.border_hovered.map(|s| s.color), Some(Color::GREEN));
    assert_eq!(style.border_pressed.map(|s| s.color), Some(Color::BLUE));
}

#[test]
fn resting_border_renders_a_stroke() {
    let button = Button::new(TextView::new("X")).style(
        ButtonStyle::new()
            .fixed_size(40.0, 20.0)
            .border(crate::style::Stroke::new(Color::RED, 2.0)),
    );
    let prims = render_button(button);
    assert!(
        rect_stroke_colors(&prims).contains(&Color::RED),
        "a resting border should render a stroked rect"
    );
}

#[test]
fn hover_border_is_absent_at_rest_and_present_on_hover() {
    let make = || {
        Button::new(TextView::new("X")).style(
            ButtonStyle::new()
                .fixed_size(40.0, 20.0)
                .border_hovered(crate::style::Stroke::new(Color::RED, 2.0)),
        )
    };
    // Only `border_hovered` is set → nothing at rest.
    assert!(
        !rect_stroke_colors(&render_button(make())).contains(&Color::RED),
        "border_hovered must NOT render while resting"
    );
    // Hovering brings the border in.
    assert!(
        rect_stroke_colors(&render_button_hovered(make())).contains(&Color::RED),
        "border_hovered should render once the button is hovered"
    );
}

#[test]
fn resting_shadow_builders_carry_into_style() {
    // Empty by default.
    assert!(ButtonStyle::new().resting_shadows.is_empty());

    // Append builder pushes onto the stack.
    let appended = ButtonStyle::new()
        .resting_shadow(Shadow::drop(0.0, 0.0, 12.0, Color::BLUE))
        .resting_shadow(Shadow::ring(1.0, Color::RED));
    assert_eq!(appended.resting_shadows.len(), 2);
    assert_eq!(
        appended.resting_shadows[0],
        Shadow::drop(0.0, 0.0, 12.0, Color::BLUE)
    );

    // Replace builder swaps the whole stack.
    let replaced = appended.resting_shadows(vec![Shadow::ring(2.0, Color::GREEN)]);
    assert_eq!(
        replaced.resting_shadows,
        vec![Shadow::ring(2.0, Color::GREEN)]
    );
}

#[test]
fn text_color_hovered_builder_carries_into_style() {
    let style = ButtonStyle::new().text_color_hovered(Color::GREEN);
    assert_eq!(style.text_color_hovered, Some(Color::GREEN));
    // Unset by default.
    assert_eq!(ButtonStyle::new().text_color_hovered, None);
}

#[test]
fn hovered_text_color_recolors_label_ink_on_hover() {
    // At rest the label uses `text_color`; once hovered it switches to
    // `text_color_hovered`.
    let style = ButtonStyle::default()
        .text_color(Color::RED)
        .text_color_hovered(Color::GREEN);

    let resting = render_button(Button::text("Chip").style(style.clone()));
    let resting_text =
        find_text_primitive(&resting).expect("button should render text content at rest");
    assert_eq!(resting_text.style.color, Color::RED);

    let hovered = render_button_hovered(Button::text("Chip").style(style));
    let hovered_text =
        find_text_primitive(&hovered).expect("button should render text content while hovered");
    assert_eq!(hovered_text.style.color, Color::GREEN);
}

#[test]
fn unset_hovered_text_color_keeps_resting_ink_on_hover() {
    // `text_color_hovered = None` means the ink does not change on hover.
    let style = ButtonStyle::default().text_color(Color::RED);

    let hovered = render_button_hovered(Button::text("Chip").style(style));
    let hovered_text =
        find_text_primitive(&hovered).expect("button should render text content while hovered");
    assert_eq!(hovered_text.style.color, Color::RED);
}

#[test]
fn test_button_primary() {
    let button = Button::text("Click").primary();
    // Primary style has different background
    assert_ne!(button.style.background, ButtonStyle::default().background);
}

#[test]
fn test_button_destructive() {
    let button = Button::text("Click").destructive();
    // Destructive style has different background
    assert_ne!(button.style.background, ButtonStyle::default().background);
}

#[test]
fn test_button_disabled() {
    let button = Button::text("Click").disabled(true);
    assert!(button.disabled);
}

#[test]
fn button_uses_pointer_cursor_by_default() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let element = Button::text("Click").build(&mut ctx);

    assert_eq!(Element::cursor_style(&element), Some(CursorStyle::Pointer));
}

#[test]
fn disabled_button_uses_not_allowed_cursor_by_default() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let element = Button::text("Click").disabled(true).build(&mut ctx);

    assert_eq!(
        Element::cursor_style(&element),
        Some(CursorStyle::NotAllowed),
    );
}

#[test]
fn button_cursor_can_be_overridden_or_inherited() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let element = Button::text("Click")
        .cursor_style(CursorStyle::Crosshair)
        .build(&mut ctx);
    assert_eq!(
        Element::cursor_style(&element),
        Some(CursorStyle::Crosshair)
    );

    let element = Button::text("Click").inherit_cursor().build(&mut ctx);
    assert_eq!(Element::cursor_style(&element), None);

    let element = Button::text("Click")
        .inherit_cursor()
        .automatic_cursor()
        .build(&mut ctx);
    assert_eq!(Element::cursor_style(&element), Some(CursorStyle::Pointer));
}

#[test]
fn disabled_button_accessibility_is_named_but_not_actionable() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let button = Button::text("Disabled").disabled(true);
    let element = button.build(&mut ctx);
    let node = Accessible::accessibility(&element).expect("button should expose accessibility");

    assert_eq!(node.name.as_deref(), Some("Disabled"));
    assert!(node.state.disabled);
    assert!(node.actions.is_empty());
}

#[test]
fn test_button_build() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let button = Button::text("Test");
    let element = button.build(&mut ctx);

    assert_eq!(element.accessibility_label.as_deref(), Some("Test"));
    assert!(!element.is_hovered());
    assert!(!element.is_pressed());
    assert!(!element.is_focused());
}

#[test]
fn button_uses_control_theme_defaults() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let element = Button::text("Themed").build(&mut ctx);

    assert_eq!(element.style.background, Color::RED);
}

#[test]
fn primary_button_uses_control_theme_variant_defaults() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let element = Button::text("Themed").primary().build(&mut ctx);

    assert_eq!(element.style.background, Color::BLUE);
}

#[test]
fn explicit_button_style_overrides_control_theme() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let style = ButtonStyle {
        background: Color::CYAN,
        ..ButtonStyle::default()
    };

    let element = Button::text("Explicit").style(style).build(&mut ctx);

    assert_eq!(element.style.background, Color::CYAN);
}

#[test]
fn test_button_rebuild() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let button1 = Button::text("Label 1");
    let mut element = button1.build(&mut ctx);

    let button2 = Button::text("Label 2").disabled(true);
    let changed = button2.rebuild(&mut element, &mut ctx);

    assert!(changed);
    assert_eq!(element.accessibility_label.as_deref(), Some("Label 2"));
    assert!(element.disabled);
}

#[test]
fn test_button_rebuild_no_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let button = Button::text("Label");
    let mut element = button.build(&mut ctx);

    let changed = button.rebuild(&mut element, &mut ctx);
    assert!(!changed);
}

#[test]
fn test_button_rebuild_detects_style_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let button = Button::text("Label");
    let mut element = button.build(&mut ctx);

    let changed = Button::text("Label")
        .control_size(ControlSize::Small)
        .shape(ButtonShape::Capsule)
        .rebuild(&mut element, &mut ctx);
    assert!(changed);
}
