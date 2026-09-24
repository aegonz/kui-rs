//! Render output + arrow / home / end caret movement tests.

use super::support::*;

#[test]
fn render_outputs_background_and_text_or_placeholder() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding(""))
        .placeholder("Email")
        .build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);
    let primitives = render_ctx.into_primitives();

    assert!(matches!(primitives.first(), Some(Primitive::Rect(_))));
    assert!(contains_text(&primitives, "Email"));
    assert!(rendered_text_uses_unconstrained_shaping(
        &primitives,
        "Email"
    ));
}

#[test]
fn focused_render_outputs_cursor_rect() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abc")).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);
    let primitives = render_ctx.into_primitives();
    let rect_count = cursor_rects(&primitives).len();

    assert_eq!(rect_count, 1);
}

#[test]
fn focused_empty_field_keeps_cursor_at_start_of_placeholder() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding(""))
        .placeholder("Email")
        .build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);
    let primitives = render_ctx.into_primitives();
    let cursor_bounds = cursor_rects(&primitives)
        .into_iter()
        .next()
        .expect("focused text field should render a cursor rect");

    assert_eq!(cursor_bounds.origin.x, element.style.padding.left);
}

/// An external `Binding<String>` shrink can land between layout
/// passes (the writer marks the OWNER dirty, but a paint-only frame —
/// e.g. the caret blink — renders this element before its next
/// rebuild/layout). Render reads the value live, so the caret index
/// must clamp to the live grapheme count synchronously; otherwise the
/// caret renders at the OLD text's end, hanging in empty space past
/// the new text for ≥1 frame (audit J9).
#[test]
fn external_binding_shrink_clamps_caret_before_next_layout() {
    let binding = test_binding("hello world");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
    focus(&element);

    // Layout against the full text: caret sits at grapheme 11 (end)
    // and `caret_offsets` covers "hello world".
    let size = element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.caret_index, 11);
    let old_end_x = element.style.padding.left + element.caret_offsets[11];

    // External write shrinks the value. No rebuild, no layout — the
    // next thing that happens is a render.
    binding.set("hi".to_string());

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);
    let primitives = render_ctx.into_primitives();
    let cursor = cursor_rects(&primitives)
        .into_iter()
        .next()
        .expect("focused field renders a caret");

    // The clamped caret (grapheme 2 of "hi") shares its prefix with the
    // old text, so the old offsets table still yields the right x.
    let clamped_x = element.style.padding.left + element.caret_offsets[2];
    assert!(
        (cursor.origin.x - clamped_x).abs() < 0.5,
        "caret must clamp to the live value's end (x={clamped_x}), not render at \
         the old text's end (x={old_end_x}); got x={}",
        cursor.origin.x,
    );
}

#[test]
fn arrow_keys_move_caret_and_text_inserts_at_caret() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    assert_eq!(element.caret_index, 3);
    assert_eq!(
        element.on_event(
            &key_event(Key::Named(NamedKey::ArrowLeft), None),
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
        ),
        EventOutcome::redraw()
    );
    assert_eq!(element.caret_index, 2);

    element.on_event(
        &key_event(Key::Character('x'), Some("x")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(binding.unwrap_get(), "abxc");
    assert_eq!(element.caret_index, 3);
}

#[test]
fn physical_arrow_key_moves_caret_when_logical_key_is_unidentified() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding).build(&mut ctx);
    focus(&element);

    assert_eq!(
        element.on_event(
            &key_event_with_physical(
                Key::Unidentified,
                crate::input::PhysicalKey::Code(crate::input::PhysicalKeyCode::ArrowLeft),
                None,
                crate::input::Modifiers::empty(),
            ),
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
        ),
        EventOutcome::redraw()
    );
    assert_eq!(element.caret_index, 2);
}

#[test]
fn arrow_keys_collapse_selection_to_range_edge() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    element.on_event(
        &key_event_with_modifiers(Key::Character('a'), None, primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );
    assert_eq!(
        element.on_event(
            &key_event(Key::Named(NamedKey::ArrowLeft), None),
            &EventContext::test_default(),
            Rect::new(Point::ZERO, size),
        ),
        EventOutcome::redraw()
    );
    assert_eq!(element.caret_index, 0);
    assert_eq!(element.selection_range(), None);

    element.on_event(
        &key_event_with_modifiers(Key::Character('a'), None, primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );
    assert_eq!(
        element.on_event(
            &key_event(Key::Named(NamedKey::ArrowRight), None),
            &EventContext::test_default(),
            Rect::new(Point::ZERO, size),
        ),
        EventOutcome::redraw()
    );
    assert_eq!(element.caret_index, 3);
    assert_eq!(element.selection_range(), None);
}

#[test]
fn shift_arrow_extends_selection_and_plain_arrow_collapses_it() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    assert_eq!(
        element.on_event(
            &key_event_with_modifiers(Key::Named(NamedKey::ArrowLeft), None, shift_modifiers()),
            &EventContext::test_default(),
            Rect::new(Point::ZERO, size),
        ),
        EventOutcome::redraw()
    );
    assert_eq!(element.caret_index, 3);
    assert_eq!(element.selection_range(), Some((3, 4)));

    assert_eq!(
        element.on_event(
            &key_event_with_modifiers(Key::Named(NamedKey::ArrowLeft), None, shift_modifiers()),
            &EventContext::test_default(),
            Rect::new(Point::ZERO, size),
        ),
        EventOutcome::redraw()
    );
    assert_eq!(element.caret_index, 2);
    assert_eq!(element.selection_range(), Some((2, 4)));

    assert_eq!(
        element.on_event(
            &key_event(Key::Named(NamedKey::ArrowRight), None),
            &EventContext::test_default(),
            Rect::new(Point::ZERO, size),
        ),
        EventOutcome::redraw()
    );
    assert_eq!(element.caret_index, 4);
    assert_eq!(element.selection_range(), None);
}

#[test]
fn home_end_and_delete_edit_from_caret() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Named(NamedKey::Home), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(element.caret_index, 0);

    assert_eq!(
        element.on_event(
            &key_event(Key::Named(NamedKey::Delete), None),
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
        ),
        EventOutcome::layout()
    );
    assert_eq!(binding.unwrap_get(), "bc");
    assert_eq!(element.caret_index, 0);

    element.on_event(
        &key_event(Key::Named(NamedKey::End), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(element.caret_index, 2);
}

#[test]
fn shift_home_end_extends_selection() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    element.on_event(
        &key_event_with_modifiers(Key::Named(NamedKey::Home), None, shift_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(element.caret_index, 0);
    assert_eq!(element.selection_range(), Some((0, 4)));

    element.on_event(
        &key_event_with_modifiers(Key::Named(NamedKey::End), None, shift_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(element.caret_index, 4);
    assert_eq!(element.selection_range(), None);
}
