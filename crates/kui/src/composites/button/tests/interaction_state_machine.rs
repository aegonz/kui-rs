//! Press-release sequencing, mouse_left interruption, focus ring tests.

use super::support::*;

#[test]
fn test_button_press_inside_release_outside_clears_pressed() {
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

    // Press inside bounds
    let (result, session) = TestButtonPress::begin(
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
    assert_eq!(result.capture_target(), Some(element.id));
    assert!(element.is_pressed());

    // End the session with the cursor OUTSIDE bounds (drag-release).
    session.end(
        &mut element,
        bounds,
        Point::new(200.0, 20.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    // Pressed state should be cleared
    assert!(!element.is_pressed());
    // Click should NOT have been triggered (released outside)
    assert_eq!(clicked.load(Ordering::SeqCst), 0);
}

#[test]
fn test_button_focus_events_toggle_focus_state() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let button = Button::text("Test");
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    let gained = element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(gained, EventOutcome::handled());
    assert!(element.is_focused());
    assert!(element.is_focus_visible());

    let visibility_changed = element.on_event(
        &InputEvent::FocusVisibilityChanged {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(visibility_changed, EventOutcome::handled());
    assert!(element.is_focused());
    assert!(!element.is_focus_visible());

    let lost = element.on_event(
        &InputEvent::FocusLost {
            reason: FocusReason::Keyboard,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(lost, EventOutcome::handled());
    assert!(!element.is_focused());
    assert!(!element.is_focus_visible());
}

#[test]
fn disabled_button_clears_in_flight_press_and_hover_on_rebuild() {
    // When a button becomes disabled mid-press, the rebuild itself cancels
    // pressed/hovered. The disabled-guard in `on_event` short-circuits
    // subsequent MouseButton events, so any cleanup that depends on a
    // later release would never run.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let button = Button::text("Test");
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    element.on_event(
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    let (_, session) = TestButtonPress::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 10.0,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.is_hovered());
    assert!(element.is_pressed());
    assert!(element.is_focused());

    assert!(
        Button::text("Test")
            .disabled(true)
            .rebuild(&mut element, &mut ctx)
    );

    // The disabled rebuild cancels pressed and hovered immediately.
    assert!(!element.is_hovered());
    assert!(!element.is_pressed());
    session.end(
        &mut element,
        bounds,
        Point::new(10.0, 10.0),
        crate::interaction::SessionEndReason::ExternalCancel,
    );

    // Focus is independent of the press/hover lifecycle; FocusLost still
    // clears it normally even when disabled.
    assert_eq!(
        element.on_event(
            &InputEvent::FocusLost {
                reason: FocusReason::Removed,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        ),
        EventOutcome::handled()
    );
    assert!(!element.is_focused());
    assert!(!element.is_focus_visible());
}

#[test]
fn spurious_mouse_left_mid_click_does_not_drop_the_click() {
    // Regression: macOS in fullscreen mode fires a spurious `CursorLeft`
    // ~3ms after a press triggers a relayout, even though the cursor has
    // not actually moved. The button used to clear `pressed` on MouseLeft
    // so the subsequent release saw `was_pressed=false` and dropped the
    // click — observable as "clicks on the top-bar Layout button do
    // nothing in fullscreen on a 2K monitor."
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let clicked = Arc::new(AtomicU32::new(0));
    let clicked_clone = clicked.clone();
    let button = Button::text("Layout").on_click(move || {
        clicked_clone.fetch_add(1, Ordering::SeqCst);
    });
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    let (press, session) = TestButtonPress::begin(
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
    assert_eq!(press.capture_target(), Some(element.id));
    assert!(element.is_pressed());

    // Spurious MouseLeft between press and release.
    element.on_event(
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(
        element.is_pressed(),
        "MouseLeft must not drop press state \
         while a session is active",
    );

    // Session end inside the button — click MUST fire.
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
fn mouse_left_during_capture_then_release_outside_clears_state_without_click() {
    // Symmetric case: spurious MouseLeft followed by a genuine
    // outside-release — no click fires (correct), state is cleaned up.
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
    element.on_event(
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    session.end(
        &mut element,
        bounds,
        Point::new(200.0, 20.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_pressed());
    assert_eq!(clicked.load(Ordering::SeqCst), 0);
}

#[test]
fn pointer_focus_keeps_keyboard_focus_without_drawing_focus_ring() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let button = Button::text("Test");
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    let gained = element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(gained, EventOutcome::handled());
    assert!(element.is_focused());
    assert!(!element.is_focus_visible());

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, bounds.size);
    let rect = render_ctx
        .into_primitives()
        .into_iter()
        .find_map(|prim| match prim {
            Primitive::Rect(rect) => Some(rect),
            _ => None,
        })
        .expect("button should render background rect");
    assert!(rect.stroke.is_none());
}

#[test]
fn keyboard_focus_draws_offset_ring_shadow_and_keyline() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let button = Button::text("Focused").style(
        ButtonStyle::default()
            .corner_radius(6.0)
            .focus_ring(Stroke::new(Color::RED, 2.0))
            .focus_ring_offset(3.0)
            .focus_shadows(vec![Shadow::ring(4.0, Color::GREEN)])
            .focus_keyline(Some(Stroke::new(Color::BLUE, 1.0))),
    );
    let mut element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, bounds.size);
    let primitives = render_ctx.into_primitives();

    let Primitive::Shadow(shadow) = &primitives[0] else {
        panic!("focused button should draw focus shadow first");
    };
    assert_eq!(shadow.bounds.left(), -3.0);
    assert_eq!(shadow.bounds.top(), -3.0);
    assert_eq!(shadow.shadow, Shadow::ring(4.0, Color::GREEN));
    assert_eq!(shadow.corner_radii, CornerRadii::all(9.0));

    let rects = primitives
        .iter()
        .filter_map(|prim| match prim {
            Primitive::Rect(rect) => Some(rect),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(rects[0].bounds.left(), -3.0);
    assert_eq!(rects[0].bounds.top(), -3.0);
    assert_eq!(rects[0].stroke, Some(Stroke::new(Color::RED, 2.0)));
    assert_eq!(rects[0].corner_radii, CornerRadii::all(9.0));
    assert_eq!(rects[1].bounds, bounds);
    assert_eq!(rects[1].stroke, Some(Stroke::new(Color::BLUE, 1.0)));
}

#[test]
fn resting_shadow_renders_behind_background_without_focus() {
    // A resting (hard-ring) shadow draws unconditionally — no focus event —
    // as the first primitive, behind the background fill.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let button = Button::text("Play").style(
        ButtonStyle::default()
            .corner_radius(5.0)
            .resting_shadows(vec![Shadow::ring(3.0, Color::GREEN)]),
    );
    let element = button.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 28.0, 28.0);

    assert!(!element.is_focused());
    assert!(!element.is_hovered());

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, bounds.size);
    let primitives = render_ctx.into_primitives();

    // First primitive is the resting shadow, on the button's own bounds/radii.
    let Primitive::Shadow(shadow) = &primitives[0] else {
        panic!("resting button should draw its resting shadow first, before the fill");
    };
    assert_eq!(shadow.shadow, Shadow::ring(3.0, Color::GREEN));
    assert_eq!(shadow.corner_radii, CornerRadii::all(5.0));
    assert_eq!(shadow.bounds, bounds);

    // The background fill comes after the shadow.
    let bg = primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Rect(rect) if rect.fill.is_some() => Some(rect),
            _ => None,
        })
        .expect("button should still draw its background fill");
    assert_eq!(bg.bounds, bounds);
}

#[test]
fn resting_blur_glow_emits_blur_group_at_rest() {
    // The Play-chip ambient glow is a blurred drop shadow; at rest it must
    // route through the blur-group pipeline (no focus required).
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let glow = Shadow::drop(0.0, 0.0, 12.0, Color::rgba(0x8e, 0xc5, 0xff, 0x47));
    let button = Button::text("Play")
        .style(ButtonStyle::default().resting_shadow(glow))
        .fixed_size(28.0, 28.0);
    let element = button.build(&mut ctx);

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, Size::new(28.0, 28.0));
    let primitives = render_ctx.into_primitives();

    // First primitive is the blurred glow group.
    let Primitive::Group(group) = &primitives[0] else {
        panic!("resting blurred glow should emit a blur group first");
    };
    assert_eq!(
        group.effect,
        Some(crate::render::GroupEffect::Blur(12.0)),
        "resting drop-shadow glow should route through the Gaussian blur group"
    );
}

#[test]
fn no_resting_shadow_by_default_emits_no_shadow_primitive() {
    // Default buttons carry an empty resting stack — no resting shadow drawn.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = Button::text("Plain").build(&mut ctx);

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, Size::new(60.0, 32.0));
    let primitives = render_ctx.into_primitives();

    // With no focus visible and an empty resting stack, nothing emits a
    // standalone Shadow or a blur group.
    assert!(
        !matches!(primitives.first(), Some(Primitive::Shadow(_)))
            && !primitives
                .iter()
                .any(|p| matches!(p, Primitive::Group(g) if g.effect.is_some())),
        "default button at rest should not draw any resting shadow"
    );
}

#[test]
fn test_button_keyboard_activation() {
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
    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    let result = element.on_event(
        &InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::Enter),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::empty(),
                repeat: false,
                text: None,
            },
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    assert_eq!(result, EventOutcome::handled());
    assert_eq!(clicked.load(Ordering::SeqCst), 1);
}
