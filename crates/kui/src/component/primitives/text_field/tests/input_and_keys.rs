//! Text input, IME, primary-shortcut, edit-key tests.

use super::support::*;

#[test]
fn mouse_press_inside_handles_without_mutating_focus_state() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("")).build(&mut ctx);
    let event = InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 5.0,
        y: 5.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };

    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);
    let (result, session) = TestSelectionDrag::begin(&mut element, &event, bounds);

    assert_eq!(result.capture_target(), Some(element.id));
    assert!(!element.is_focused());
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn keyboard_text_appends_to_binding() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "a");
    assert_eq!(element.caret_index, 1);
}

#[test]
fn ime_composition_renders_preedit_without_committing_binding() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
    focus(&element);

    let result = element.on_event(
        &ime_composition("あ", Some(("あ".len(), "あ".len()))),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let primitives = render_ctx.into_primitives();

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "");
    assert_eq!(element.ime_preedit, "あ");
    assert!(contains_text(&primitives, "あ"));
}

#[test]
fn ime_commit_inserts_text_and_clears_preedit() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    element.on_event(
        &ime_composition("あ", Some(("あ".len(), "あ".len()))),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    let result = element.on_event(
        &ime_commit("あ"),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "あ");
    assert_eq!(element.caret_index, 1);
    assert!(element.ime_preedit.is_empty());
    assert_eq!(element.ime_cursor, None);
}

#[test]
fn ime_disabled_clears_active_preedit() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    element.on_event(
        &ime_composition("あ", Some(("あ".len(), "あ".len()))),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    assert_eq!(element.ime_preedit, "あ");

    let result = element.on_event(
        &InputEvent::ImeDisabled {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    assert!(result.needs_redraw());
    assert!(element.ime_preedit.is_empty());
    assert_eq!(element.ime_cursor, None);
    // Value untouched — the preedit was never committed.
    assert_eq!(binding.unwrap_get(), "");
}

#[test]
fn ime_disabled_with_no_preedit_is_ignored() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding).build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &InputEvent::ImeDisabled {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    assert_eq!(result, EventOutcome::ignored());
}

#[test]
fn ime_commit_replaces_selected_text() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);
    element.select_all();

    let result = element.on_event(
        &ime_commit("文"),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "文");
    assert_eq!(element.caret_index, 1);
    assert_eq!(element.selection_range(), None);
}

#[test]
fn keyboard_navigation_treats_grapheme_clusters_as_single_units() {
    let binding = test_binding("e\u{301}b");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    assert_eq!(element.value_grapheme_len(), 2);
    assert_eq!(element.caret_index, 2);

    element.on_event(
        &key_event(Key::Named(NamedKey::ArrowLeft), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(element.caret_index, 1);

    element.on_event(
        &key_event(Key::Named(NamedKey::Backspace), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(binding.unwrap_get(), "b");
    assert_eq!(element.caret_index, 0);
}

#[test]
fn primary_shortcut_a_selects_all_and_renders_selection() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    let result = element.on_event(
        &key_event_with_modifiers(Key::Character('a'), Some("a"), primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(result, EventOutcome::redraw());
    assert_eq!(binding.unwrap_get(), "abcd");
    assert_eq!(element.caret_index, 4);
    assert_eq!(element.selection_range(), Some((0, 4)));

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let primitives = render_ctx.into_primitives();
    let selection_rects = selection_rects(&primitives, element.style.selection_color);

    assert_eq!(selection_rects.len(), 1);
    assert!(cursor_rects(&primitives).is_empty());
}

#[test]
fn primary_shortcut_a_uses_physical_key_when_logical_key_is_unidentified() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    let result = element.on_event(
        &key_event_with_physical(
            Key::Unidentified,
            crate::input::PhysicalKey::Code(crate::input::PhysicalKeyCode::KeyA),
            None,
            primary_shortcut_modifiers(),
        ),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(result, EventOutcome::redraw());
    assert_eq!(binding.unwrap_get(), "abcd");
    assert_eq!(element.selection_range(), Some((0, 4)));

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    assert_eq!(
        selection_rects(&render_ctx.into_primitives(), element.style.selection_color).len(),
        1
    );
}

#[test]
fn primary_shortcut_a_on_empty_field_does_not_leave_stale_selection_anchor() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    let result = element.on_event(
        &key_event_with_modifiers(Key::Character('a'), Some("a"), primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );
    assert_eq!(result, EventOutcome::handled());
    assert_eq!(element.selection_range(), None);

    element.on_event(
        &key_event(Key::Character('x'), Some("x")),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(binding.unwrap_get(), "x");
    assert_eq!(element.selection_range(), None);
}

#[test]
fn text_input_replaces_selected_text() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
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
    let result = element.on_event(
        &key_event(Key::Character('x'), Some("x")),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "x");
    assert_eq!(element.caret_index, 1);
    assert_eq!(element.selection_range(), None);
}

#[test]
fn layout_after_text_input_places_caret_at_current_character_index() {
    let binding = test_binding("");
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = TextField::new(binding.clone());
    let mut element = view.build(&mut build_ctx);
    focus(&element);

    element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    // The keystroke asked for this layout itself, so the rebuild between the
    // two reports nothing.
    assert!(!TextField::new(binding).rebuild(&mut element, &mut build_ctx));
    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let cursor_bounds = cursor_rects(&render_ctx.into_primitives())
        .into_iter()
        .next()
        .expect("focused text field should render a cursor");
    let expected_x = element.style.padding.left + element.caret_offsets[element.caret_index];

    assert_eq!(element.caret_index, 1);
    assert!((cursor_bounds.origin.x - expected_x).abs() < 0.1);
}

#[test]
fn keyboard_input_is_ignored_until_field_is_focused() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);

    let result = element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "");
}

#[test]
fn escape_is_ignored_by_default() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Escape), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "abc");
}

#[test]
fn escape_clear_behavior_clears_value_without_clearing_focus() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .escape_behavior(TextFieldEscapeBehavior::Clear)
        .build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Escape), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "");
    assert_eq!(element.caret_index, 0);

    let empty_result = element.on_event(
        &key_event(Key::Named(NamedKey::Escape), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(empty_result, EventOutcome::handled());
}

#[test]
fn escape_clear_or_blur_clears_value_before_clearing_focus() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .clear_or_blur_on_escape()
        .build(&mut ctx);
    focus(&element);

    let clear_result = element.on_event(
        &key_event(Key::Named(NamedKey::Escape), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(clear_result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "");
    assert_eq!(element.caret_index, 0);

    let blur_result = element.on_event(
        &key_event(Key::Named(NamedKey::Escape), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(blur_result, EventOutcome::clear_focus());
}

#[test]
fn backspace_removes_last_character() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Named(NamedKey::Backspace), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(binding.unwrap_get(), "ab");
    assert_eq!(element.caret_index, 2);
}

#[test]
fn backspace_removes_selected_text() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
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
    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Backspace), None),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "");
    assert_eq!(element.caret_index, 0);
    assert_eq!(element.selection_range(), None);
}

#[test]
fn delete_key_is_handled_without_changing_end_cursor_text() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Delete), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::handled());
    assert_eq!(binding.unwrap_get(), "abc");
}

#[test]
fn delete_removes_selected_text() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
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
    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Delete), None),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "");
    assert_eq!(element.caret_index, 0);
    assert_eq!(element.selection_range(), None);
}

#[test]
fn enter_runs_submit_callback() {
    let submitted = Arc::new(AtomicUsize::new(0));
    let submitted_clone = submitted.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding(""))
        .on_submit(move || {
            submitted_clone.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Named(NamedKey::Enter), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(submitted.load(Ordering::SeqCst), 1);
}

#[test]
fn enter_with_submit_blurs_releases_focus() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding(""))
        .on_submit(|| {})
        .submit_blurs(true)
        .build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Enter), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::clear_focus());
}

#[test]
fn enter_without_submit_blurs_keeps_focus() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding(""))
        .on_submit(|| {})
        .build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Enter), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::handled());
}

// ---- Input filtering (InputFilter) ----

#[test]
fn decimal_filter_accepts_digits_and_one_dot() {
    // Pure predicate over the prospective field value. Intermediate
    // states the user types through (empty, leading dot, trailing dot)
    // are allowed; commit-time parsing normalizes them.
    assert!(InputFilter::Decimal.accepts(""));
    assert!(InputFilter::Decimal.accepts("1"));
    assert!(InputFilter::Decimal.accepts("12"));
    assert!(InputFilter::Decimal.accepts("12.5"));
    assert!(InputFilter::Decimal.accepts(".5"));
    assert!(InputFilter::Decimal.accepts("2."));
}

#[test]
fn decimal_filter_rejects_letters_signs_and_second_dot() {
    assert!(!InputFilter::Decimal.accepts("1a"));
    assert!(!InputFilter::Decimal.accepts("a"));
    assert!(!InputFilter::Decimal.accepts("-1"));
    assert!(!InputFilter::Decimal.accepts("1.2.3"));
    assert!(!InputFilter::Decimal.accepts("1 "));
}

#[test]
fn integer_filter_rejects_dot_and_letters() {
    assert!(InputFilter::Integer.accepts(""));
    assert!(InputFilter::Integer.accepts("120"));
    assert!(!InputFilter::Integer.accepts("1.2"));
    assert!(!InputFilter::Integer.accepts("1a"));
}

#[test]
fn unrestricted_filter_accepts_anything() {
    assert!(InputFilter::Unrestricted.accepts("abc"));
    assert!(InputFilter::Unrestricted.accepts("1.2.3"));
}

#[test]
fn default_text_field_is_unrestricted() {
    // Filtering is opt-in: a plain field still accepts letters.
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Character('x'), Some("x")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(binding.unwrap_get(), "x");
}

#[test]
fn decimal_input_filter_blocks_non_numeric_keystrokes() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .input_filter(InputFilter::Decimal)
        .build(&mut ctx);
    focus(&element);

    // Digits accepted.
    element.on_event(
        &key_event(Key::Character('1'), Some("1")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    element.on_event(
        &key_event(Key::Character('2'), Some("2")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(binding.unwrap_get(), "12");

    // One decimal point + digit accepted.
    element.on_event(
        &key_event(Key::Character('.'), Some(".")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    element.on_event(
        &key_event(Key::Character('5'), Some("5")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(binding.unwrap_get(), "12.5");

    // A second decimal point is ignored, value unchanged.
    let second_dot = element.on_event(
        &key_event(Key::Character('.'), Some(".")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(second_dot, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "12.5");

    // A letter is ignored, value unchanged.
    let letter = element.on_event(
        &key_event(Key::Character('x'), Some("x")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(letter, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "12.5");
}

#[test]
fn numeric_convenience_matches_decimal_filter() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).numeric().build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Character('3'), Some("3")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    let letter = element.on_event(
        &key_event(Key::Character('z'), Some("z")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(letter, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "3");
}

#[test]
fn decimal_filter_rejects_pasted_text_with_letters() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .input_filter(InputFilter::Decimal)
        .build(&mut ctx);
    focus(&element);

    // Multi-character commit containing a letter is rejected as a unit.
    element.on_event(
        &ime_commit("9a"),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    assert_eq!(binding.unwrap_get(), "");

    // A clean numeric commit is accepted.
    element.on_event(
        &ime_commit("9.5"),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );
    assert_eq!(binding.unwrap_get(), "9.5");
}

#[test]
fn max_length_rejects_overflow_and_keeps_value() {
    let binding = test_binding("12");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .max_length(2)
        .build(&mut ctx);
    focus(&element);
    // caret is at end (2); a third digit must be rejected outright.
    let result = element.on_event(
        &key_event(Key::Character('3'), Some("3")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "12");
    assert_eq!(element.caret_index, 2);
}

#[test]
fn max_length_accepts_up_to_limit() {
    let binding = test_binding("1");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .max_length(2)
        .build(&mut ctx);
    focus(&element);
    let result = element.on_event(
        &key_event(Key::Character('2'), Some("2")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(result, EventOutcome::layout());
    assert_eq!(binding.unwrap_get(), "12");
    assert_eq!(element.caret_index, 2);
}

#[test]
fn arrow_right_at_end_fires_on_nav_next() {
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("12"))
        .on_nav_next(move || {
            f.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element); // caret_index == 2 (end)
    let result = element.on_event(
        &key_event(Key::Named(NamedKey::ArrowRight), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(result, EventOutcome::handled());
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn arrow_left_at_start_fires_on_nav_prev() {
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("12"))
        .on_nav_prev(move || {
            f.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element);
    element.caret_index = 0;
    let result = element.on_event(
        &key_event(Key::Named(NamedKey::ArrowLeft), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(result, EventOutcome::handled());
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn backspace_at_start_fires_on_nav_prev_without_mutating() {
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let binding = test_binding("x");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .on_nav_prev(move || {
            f.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element);
    element.caret_index = 0; // position at start, with non-empty value
    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Backspace), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(result, EventOutcome::handled());
    assert_eq!(fired.load(Ordering::SeqCst), 1);
    assert_eq!(binding.unwrap_get(), "x"); // 'x' must NOT be deleted
}

#[test]
fn mid_field_arrow_moves_caret_and_does_not_navigate() {
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("12"))
        .on_nav_prev(move || {
            f.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element);
    element.caret_index = 1; // mid-field
    let _ = element.on_event(
        &key_event(Key::Named(NamedKey::ArrowLeft), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(fired.load(Ordering::SeqCst), 0);
    assert_eq!(element.caret_index, 0);
}

#[test]
fn style_carries_focused_background_and_ink_overrides() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let style = TextFieldStyle {
        background_focused: Color::rgb(0x11, 0x22, 0x33),
        text_color_focused: Color::rgb(0x44, 0x55, 0x66),
        ..TextFieldStyle::default()
    };
    let element = TextField::new(test_binding("9"))
        .style(style)
        .build(&mut ctx);
    assert_eq!(
        element.style.background_focused,
        Color::rgb(0x11, 0x22, 0x33)
    );
    assert_eq!(
        element.style.text_color_focused,
        Color::rgb(0x44, 0x55, 0x66)
    );
}

// ---- max_length: pasted/IME run rejected as a unit ----

#[test]
fn max_length_rejects_pasted_run_as_a_unit() {
    let binding = test_binding("12");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .max_length(2)
        .build(&mut ctx);
    focus(&element);
    // Committing "345" onto a maxed "12" would yield "12345" (>2) — rejected whole.
    let _ = element.on_event(
        &ime_commit("345"),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(binding.unwrap_get(), "12");
}

// ---- nav: Shift+ArrowLeft at start does NOT navigate ----

#[test]
fn shift_arrow_left_at_start_does_not_fire_on_nav_prev() {
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("ab"))
        .on_nav_prev(move || {
            f.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element);
    element.caret_index = 0;
    let _ = element.on_event(
        &key_event_with_modifiers(Key::Named(NamedKey::ArrowLeft), None, shift_modifiers()),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert_eq!(fired.load(Ordering::SeqCst), 0);
}

// ---- render: focused background is used when focused ----

fn rect_has_fill(primitive: &Primitive, color: Color) -> bool {
    match primitive {
        Primitive::Rect(rect) => rect.fill == Some(crate::style::Paint::Solid(color)),
        Primitive::Group(group) => group.primitives.iter().any(|p| rect_has_fill(p, color)),
        _ => false,
    }
}

#[test]
fn render_uses_focused_background_when_focused() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let focused_bg = Color::rgb(0x10, 0x20, 0x30);
    let style = TextFieldStyle {
        background_focused: focused_bg,
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(test_binding("9"))
        .style(style)
        .build(&mut build_ctx);
    focus(&element);
    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let primitives = render_ctx.into_primitives();
    // The focused background fill must appear among the rendered rects.
    let found = primitives.iter().any(|p| rect_has_fill(p, focused_bg));
    assert!(found, "focused background fill should be rendered");
}

const HEBREW: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";

#[test]
fn typed_line_and_paragraph_separators_are_rejected() {
    let binding = test_binding("a");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);
    element.caret_index = 1;

    for separator in ['\u{2028}', '\u{2029}'] {
        let text = separator.to_string();
        let result = element.on_event(
            &key_event(Key::Character(separator), Some(&text)),
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
        );
        assert_eq!(result, EventOutcome::ignored(), "{separator:?}");
        assert_eq!(binding.unwrap_get(), "a", "{separator:?}");
        assert_eq!(element.caret_index, 1, "{separator:?}");
    }
}

/// Every separator the shaping guard maps (`kui_text`'s `separators`) is rejected
/// on insert, so typing never puts one into a single-line value.
#[test]
fn every_separator_the_shaping_guard_maps_is_rejected_when_typed() {
    let separators: Vec<char> = ('\0'..=char::MAX)
        .filter(|&c| kui_text::internal::is_unsplit_paragraph_separator(c))
        .collect();
    assert!(!separators.is_empty());

    let binding = test_binding("a");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);
    element.caret_index = 1;

    for separator in separators {
        let text = separator.to_string();
        let result = element.on_event(
            &key_event(Key::Character(separator), Some(&text)),
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
        );
        assert_eq!(result, EventOutcome::ignored(), "{separator:?}");
        assert_eq!(binding.unwrap_get(), "a", "{separator:?}");
        assert_eq!(element.caret_index, 1, "{separator:?}");
    }
}

#[test]
fn an_ime_commit_holding_a_paragraph_separator_is_rejected() {
    let binding = test_binding("a");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);
    element.caret_index = 1;

    let result = element.on_event(
        &ime_commit(&format!("\u{2029}{HEBREW}")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::handled());
    assert_eq!(binding.unwrap_get(), "a");
}

#[test]
fn an_accessibility_write_holding_a_paragraph_separator_is_rejected() {
    use crate::accessibility::AccessibilityActionRequest;

    let binding = test_binding("ab");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    element.caret_index = 1;

    let result = element.perform_accessibility_action(&AccessibilityActionRequest::SetValue(
        format!("x\u{2029}{HEBREW}"),
    ));

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "ab");
    assert_eq!(
        element.caret_index, 1,
        "a rejected write restores the caret"
    );
    assert_eq!(element.selection_anchor, None);
}

#[test]
fn an_accessibility_selection_replacement_holding_a_paragraph_separator_is_rejected() {
    use crate::accessibility::AccessibilityActionRequest;

    let binding = test_binding("ab");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    element.caret_index = 2;
    element.selection_anchor = Some(0);

    let result = element.perform_accessibility_action(
        &AccessibilityActionRequest::ReplaceSelectedText(format!("x\u{2029}{HEBREW}")),
    );

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "ab");
    assert_eq!(element.caret_index, 2, "a rejected write keeps the caret");
    assert_eq!(
        element.selection_anchor,
        Some(0),
        "a rejected write keeps the selection"
    );
}

#[test]
fn typing_around_a_rejected_separator_then_hebrew_lays_out() {
    let binding = test_binding("");
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding.clone()).build(&mut build_ctx);
    focus(&element);
    let bounds = Rect::from_xywh(0.0, 0.0, 240.0, 40.0);

    let _ = element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        bounds,
    );
    let _ = element.on_event(
        &key_event(Key::Character('\u{2029}'), Some("\u{2029}")),
        &EventContext::test_default(),
        bounds,
    );
    let _ = element.on_event(&ime_commit(HEBREW), &EventContext::test_default(), bounds);
    let size = element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    assert_eq!(binding.unwrap_get(), format!("a{HEBREW}"));
    assert!(size.width > 0.0);
    assert_eq!(
        element.caret_offsets.len(),
        6,
        "a + four letters: six stops"
    );
}

/// A value set from outside keeps its separator; the shaping guard
/// (GPU-17) lays it out on one line and caret stops stay per grapheme.
#[test]
fn a_programmatic_value_holding_a_separator_lays_out() {
    let binding = test_binding(&format!("a\u{2029}{HEBREW}"));
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    assert!(size.width > 0.0);
    // a, U+2029 and four Hebrew letters: six graphemes, seven caret stops.
    assert_eq!(element.caret_offsets.len(), 7);
    assert!(element.caret_offsets.iter().all(|x| x.is_finite()));
}
