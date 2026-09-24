//! Pointer press / move / release / drag / capture-lost tests.

use super::support::*;

/// layout-v2: build a single-pass [`LayoutCtx`] pinned to an explicit
/// `animation_time`. The auto-scroll tick reads `ctx.animation_time()`, so the
/// drag tests advance time across direct leaf `layout` calls (which bypass the
/// owner cache) to drive the scroll. `LayoutCtx::for_test` hardcodes
/// `Instant::now()`, so those passes use the crate-internal `LayoutCtx::new`
/// instead.
fn layout_ctx_at<'a>(
    owner: &'a mut LayoutOwner,
    env: &'a Environment,
    transaction: &'a Transaction,
    animation_time: std::time::Instant,
) -> LayoutCtx<'a> {
    LayoutCtx::new(
        owner,
        env,
        transaction,
        animation_time,
        None,
        None,
        None,
        crate::layout::EdgeInsets::ZERO,
        false,
    )
}

#[test]
fn pointer_press_moves_caret_to_nearest_measured_offset() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    let char_width = element.style.font_size * 0.6;
    let event = InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: element.style.padding.left + char_width * 1.6,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };

    let bounds = Rect::from_xywh(0.0, 0.0, 240.0, 40.0);
    let (result, session) = TestSelectionDrag::begin(&mut element, &event, bounds);

    assert_eq!(result.capture_target(), Some(element.id));
    assert_eq!(element.caret_index, 2);
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn pointer_move_without_active_selection_is_ignored() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 40.0)),
        &mut layout_ctx,
    );

    let result = element.on_event(
        &InputEvent::MouseMoved {
            x: element.style.padding.left,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(element.selection_range(), None);
}

#[test]
fn pointer_release_without_active_selection_is_ignored() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 40.0)),
        &mut layout_ctx,
    );

    let result = element.on_event(
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: false,
            x: element.style.padding.left,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(element.selection_range(), None);
}

#[test]
fn pointer_release_without_drag_clears_pointer_selection_anchor() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 40.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);
    let char_width = element.style.font_size * 0.6;
    let x = element.style.padding.left + char_width * 1.6;

    let (outcome, session) = TestSelectionDrag::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    assert_eq!(outcome.capture_target(), Some(element.id));
    assert_eq!(element.caret_index, 2);
    assert_eq!(element.selection_anchor, Some(2));

    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert_eq!(element.selection_range(), None);
    assert_eq!(element.selection_anchor, None);
}

#[test]
fn pointer_drag_selects_text_and_renders_selection() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    focus(&element);
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 40.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);
    let char_width = element.style.font_size * 0.6;
    let start_x = element.style.padding.left + char_width * 0.1;
    let end_x = element.style.padding.left + char_width * 3.6;

    let (outcome, mut session) = TestSelectionDrag::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: start_x,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    assert_eq!(outcome.capture_target(), Some(element.id));
    session.move_to(&mut element, bounds, Point::new(end_x, 10.0));
    assert_eq!(element.caret_index, 4);
    assert_eq!(element.selection_range(), Some((0, 4)));

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let primitives = render_ctx.into_primitives();
    assert_eq!(
        selection_rects(&primitives, element.style.selection_color).len(),
        1
    );
    assert!(cursor_rects(&primitives).is_empty());

    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert_eq!(element.selection_range(), Some((0, 4)));
}

#[test]
fn pointer_drag_selection_ignores_vertical_bounds() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    focus(&element);
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 40.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);
    let char_width = element.style.font_size * 0.6;
    let start_x = element.style.padding.left + char_width * 0.1;
    let end_x = element.style.padding.left + char_width * 2.6;

    let (outcome, mut session) = TestSelectionDrag::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: start_x,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    assert_eq!(outcome.capture_target(), Some(element.id));
    session.move_to(&mut element, bounds, Point::new(end_x, -120.0));
    assert_eq!(element.selection_range(), Some((0, 3)));
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn pointer_drag_auto_scrolls_right_when_stationary_past_content_edge() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let start = Instant::now();
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    // layout-v2: the seed pass runs before the pointer selection is active, so
    // its animation time is a no-op for auto-scroll; `for_test` (time = now) is
    // equivalent. The timed passes below use `layout_ctx_at` with an explicit
    // `start + Δ` so the auto-scroll tick sees advancing time.
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element =
        TextField::new(test_binding("abcdefghijklmnopqrstuvwxyz")).build(&mut build_ctx);
    focus(&element);
    let constraints = BoxConstraints::tight(Size::new(96.0, 40.0));
    let size = element.layout(constraints, &mut layout_ctx);
    let bounds = Rect::new(Point::ZERO, size);
    let content_bounds = element.content_bounds_for_size(size);
    element.caret_index = 0;
    element.horizontal_scroll = 0.0;

    let (_, mut session) = TestSelectionDrag::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: content_bounds.left() + 1.0,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    assert!(element.selecting_with_pointer);
    session.move_to(
        &mut element,
        bounds,
        Point::new(content_bounds.right() + 20.0, 10.0),
    );
    let scroll_before_tick = element.horizontal_scroll;
    let selection_before_tick = element.selection_range();

    // layout-v2: the auto-scroll tick is driven by `ctx.animation_time()`.
    // Each timed pass is a direct leaf `layout` call (the owner cache is only
    // consulted via `layout_child`), so the body re-runs every frame with the
    // advancing time even though the constraints are unchanged.
    {
        let mut tick_owner = LayoutOwner::new();
        let mut tick_ctx = layout_ctx_at(
            &mut tick_owner,
            &env,
            &transaction,
            start + Duration::from_millis(16),
        );
        element.layout(constraints, &mut tick_ctx);
    }
    {
        let mut tick_owner = LayoutOwner::new();
        let mut tick_ctx = layout_ctx_at(
            &mut tick_owner,
            &env,
            &transaction,
            start + Duration::from_millis(66),
        );
        element.layout(constraints, &mut tick_ctx);
    }

    assert!(element.horizontal_scroll > scroll_before_tick);
    assert!(element.selection_range() >= selection_before_tick);
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn pointer_drag_auto_scrolls_left_when_stationary_before_content_edge() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let start = Instant::now();
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    // layout-v2: the seed pass runs before the pointer selection is active, so
    // its animation time is a no-op for auto-scroll; `for_test` (time = now) is
    // equivalent. The timed passes below use `layout_ctx_at` with an explicit
    // `start + Δ` so the auto-scroll tick sees advancing time.
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element =
        TextField::new(test_binding("abcdefghijklmnopqrstuvwxyz")).build(&mut build_ctx);
    focus(&element);
    let constraints = BoxConstraints::tight(Size::new(96.0, 40.0));
    let size = element.layout(constraints, &mut layout_ctx);
    let content_bounds = element.content_bounds_for_size(size);
    let max_scroll = element.max_horizontal_scroll(content_bounds.width());
    assert!(max_scroll > 0.0);

    element.horizontal_scroll = max_scroll;
    element.caret_index = element.value_grapheme_len();
    element.selection_anchor = Some(element.value_grapheme_len());
    element.selecting_with_pointer = true;
    element.pointer_selection_local_x = content_bounds.left() - 20.0;
    element.pointer_selection_last_tick = Some(start);
    let scroll_before_tick = element.horizontal_scroll;

    {
        let mut tick_owner = LayoutOwner::new();
        let mut tick_ctx = layout_ctx_at(
            &mut tick_owner,
            &env,
            &transaction,
            start + Duration::from_millis(50),
        );
        element.layout(constraints, &mut tick_ctx);
    }

    assert!(element.horizontal_scroll < scroll_before_tick);
}

#[test]
fn pointer_drag_auto_scroll_noops_when_text_fits() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let start = Instant::now();
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    // layout-v2: the seed pass runs before the pointer selection is active, so
    // its animation time is a no-op for auto-scroll; `for_test` (time = now) is
    // equivalent. The timed passes below use `layout_ctx_at` with an explicit
    // `start + Δ` so the auto-scroll tick sees advancing time.
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    focus(&element);
    let constraints = BoxConstraints::tight(Size::new(240.0, 40.0));
    let size = element.layout(constraints, &mut layout_ctx);
    let content_bounds = element.content_bounds_for_size(size);

    element.selecting_with_pointer = true;
    element.pointer_selection_local_x = content_bounds.right() + 20.0;
    {
        let mut tick_owner = LayoutOwner::new();
        let mut tick_ctx = layout_ctx_at(
            &mut tick_owner,
            &env,
            &transaction,
            start + Duration::from_millis(50),
        );
        element.layout(constraints, &mut tick_ctx);
    }

    assert_eq!(element.horizontal_scroll, 0.0);
    assert_eq!(element.selection_range(), None);
}

#[test]
fn mouse_left_during_pointer_selection_keeps_selection_active() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    focus(&element);
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 40.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);
    let char_width = element.style.font_size * 0.6;
    let start_x = element.style.padding.left + char_width * 0.1;
    let end_x = element.style.padding.left + char_width * 3.6;
    let middle_x = element.style.padding.left + char_width * 1.6;

    let (_, mut session) = TestSelectionDrag::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: start_x,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    session.move_to(&mut element, bounds, Point::new(end_x, 10.0));
    assert_eq!(element.selection_range(), Some((0, 4)));

    element.on_event(
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.selecting_with_pointer);

    // MouseLeft is dispatched as a normal pointer event; the selection
    // session ignores it and continues to drive moves through the
    // session handler, mirroring how the live dispatcher behaves.
    session.move_to(&mut element, bounds, Point::new(middle_x, 10.0));
    assert_eq!(element.selection_range(), Some((0, 2)));
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn pointer_capture_lost_finishes_active_pointer_selection() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 40.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);
    let press_x = element.style.padding.left;

    let (_, session) = TestSelectionDrag::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: press_x,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    assert!(element.selecting_with_pointer);

    element.on_event(
        &InputEvent::PointerCaptureLost {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.selecting_with_pointer);
    assert_eq!(element.selection_anchor, None);
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}
