//! Caret offset / blink / scroll-into-view tests.

use super::support::*;

#[test]
fn layout_uses_shaped_caret_offsets_from_text_measurer() {
    let mut env = Environment::new();
    let measurer = TextMeasurer::new();
    env.insert(measurer.clone());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("office")).build(&mut build_ctx);

    element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    assert_eq!(
        element.caret_offsets,
        measurer.caret_offsets("office", &element.text_style, None)
    );
}

#[test]
fn layout_uses_grapheme_caret_offsets_from_text_measurer() {
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("e\u{301}b")).build(&mut build_ctx);

    element.layout(
        BoxConstraints::loose(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    assert_eq!(element.caret_index, 2);
    assert_eq!(element.caret_offsets.len(), 3);
}

#[test]
fn fallback_caret_offsets_use_grapheme_boundaries() {
    let style = TextStyle::default();
    let offsets = caret_offsets_for_text("e\u{301}b", &style, |prefix, _| {
        prefix.chars().count() as f32
    });

    assert_eq!(offsets, vec![0.0, 2.0, 3.0]);
}

#[test]
fn caret_blink_alpha_fades_smoothly_around_blink_edges() {
    let epoch = Instant::now();
    let on_minus_fade = CARET_BLINK_ON - CARET_BLINK_FADE;

    // Fully visible during the on-portion before the fade-out window.
    assert!((caret_blink_alpha(epoch, epoch) - 1.0).abs() < 1e-4);
    assert!((caret_blink_alpha(epoch, epoch + on_minus_fade) - 1.0).abs() < 1e-4);
    // Mid-fade alpha falls strictly between 0 and 1.
    let mid_fade = caret_blink_alpha(epoch, epoch + CARET_BLINK_ON - Duration::from_millis(40));
    assert!(
        (0.0..1.0).contains(&mid_fade),
        "expected partial fade, got {mid_fade}"
    );
    // Fully invisible during the off-portion before the fade-in window.
    assert!(caret_blink_alpha(epoch, epoch + CARET_BLINK_ON + Duration::from_millis(50)) < 1e-4);
    // Cycles back to fully visible on the next period.
    assert!((caret_blink_alpha(epoch, epoch + CARET_BLINK_PERIOD) - 1.0).abs() < 1e-4);
}

#[test]
fn caret_blink_transition_delay_tracks_next_phase_boundary() {
    let epoch = Instant::now();

    assert_eq!(
        duration_until_next_caret_blink_transition(epoch, epoch),
        CARET_BLINK_ON
    );
    assert_eq!(
        duration_until_next_caret_blink_transition(
            epoch,
            epoch + CARET_BLINK_ON - Duration::from_millis(1)
        ),
        Duration::from_millis(1)
    );
    assert_eq!(
        duration_until_next_caret_blink_transition(epoch, epoch + CARET_BLINK_ON),
        CARET_BLINK_ON
    );
    assert_eq!(
        duration_until_next_caret_blink_transition(
            epoch,
            epoch + CARET_BLINK_PERIOD - Duration::from_millis(1)
        ),
        Duration::from_millis(1)
    );
}

#[test]
fn focused_render_hides_cursor_during_off_blink_phase() {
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
    element.render_at(&mut render_ctx, size, element.blink_epoch + CARET_BLINK_ON);

    assert!(cursor_rects(&render_ctx.into_primitives()).is_empty());
}

#[test]
fn caret_scrolls_into_view_when_text_is_wider_than_field() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcdefghijklmnop")).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(72.0, 34.0)),
        &mut layout_ctx,
    );
    assert!(element.horizontal_scroll > 0.0);

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let cursor_bounds = cursor_rects(&render_ctx.into_primitives())
        .into_iter()
        .next()
        .expect("focused overflowing field should render cursor");
    let content_right = size.width - element.style.padding.right;

    assert!(cursor_bounds.right() <= content_right);
    assert!(cursor_bounds.left() >= element.style.padding.left);
}

#[test]
fn caret_scroll_keeps_trailing_padding_at_text_end() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcdefghijklmnop")).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(72.0, 34.0)),
        &mut layout_ctx,
    );
    let content_width = size.width - element.style.padding.horizontal();
    let expected_scroll =
        (element.text_size.width + CARET_WIDTH + CARET_SCROLL_PADDING - content_width).max(0.0);

    assert!((element.horizontal_scroll - expected_scroll).abs() < 0.1);

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let cursor_bounds = cursor_rects(&render_ctx.into_primitives())
        .into_iter()
        .next()
        .expect("focused overflowing field should render cursor");
    let content_right = size.width - element.style.padding.right;

    assert!((content_right - cursor_bounds.right() - CARET_SCROLL_PADDING).abs() < 0.1);
}

#[test]
fn keyboard_caret_movement_updates_scroll_without_relayout() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcdefghijklmnop")).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(72.0, 34.0)),
        &mut layout_ctx,
    );
    assert!(element.horizontal_scroll > 0.0);

    element.on_event(
        &key_event(Key::Named(NamedKey::Home), None),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );
    assert_eq!(element.caret_index, 0);
    assert_eq!(element.horizontal_scroll, 0.0);

    for _ in 0..element.value_grapheme_len() {
        element.on_event(
            &key_event(Key::Named(NamedKey::ArrowRight), None),
            &EventContext::test_default(),
            Rect::new(Point::ZERO, size),
        );
    }

    assert_eq!(element.caret_index, element.value_grapheme_len());
    assert!(element.horizontal_scroll > 0.0);
}

#[test]
fn tight_field_at_text_width_does_not_scroll_leading_characters() {
    // Reproduces the tab-rename clip: the field auto-sizes around its text
    // (intrinsic = text_width + padding.horizontal), so content_width ==
    // text_size.width. With caret at the end the algorithm must NOT scroll
    // — there's no overflow, just the caret sitting at the trailing edge.
    // Tight style mirrors `tab_rename_field_style` in client-app: small
    // padding, zero min_size.width so the field collapses around its text.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let tight_style = TextFieldStyle {
        padding: EdgeInsets::symmetric(6.0, 2.0),
        min_size: Size::new(0.0, 24.0),
        font_size: 12.0,
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(test_binding("dsfdsfds"))
        .style(tight_style)
        .build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::loose(Size::new(188.0, 28.0)),
        &mut layout_ctx,
    );
    let content_width = element.content_width_for_size(size);
    assert!(
        (content_width - element.text_size.width).abs() < 0.5,
        "test precondition: content_width should match text_size.width \
         (got content_width={content_width}, text_size.width={})",
        element.text_size.width,
    );
    assert_eq!(
        element.caret_index,
        element.value_grapheme_len(),
        "caret should sit at the end of the just-measured text",
    );
    assert_eq!(
        element.horizontal_scroll, 0.0,
        "tight-fitting field must not scroll leading characters out of view"
    );
}

#[test]
fn text_fits_in_field_keeps_scroll_zero_with_caret_at_end() {
    // Regression for tab-rename UX: when the rendered text width is at or
    // just under the content width, leading characters must not be clipped
    // to satisfy the trailing CARET_SCROLL_PADDING. Scroll only kicks in
    // when the text genuinely overflows.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("abcd")).build(&mut build_ctx);
    focus(&element);

    // Pick a field width comfortably wider than "abcd": the text fits, so
    // even with caret at the end no scroll should be applied.
    let size = element.layout(
        BoxConstraints::tight(Size::new(120.0, 34.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.caret_index, element.value_grapheme_len());
    assert_eq!(
        element.horizontal_scroll, 0.0,
        "fitting text must not scroll even when caret sits at the end"
    );

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let cursor_bounds = cursor_rects(&render_ctx.into_primitives())
        .into_iter()
        .next()
        .expect("focused fitting field should still render the caret");
    // Caret should sit just past the text (no leading clipping).
    assert!(cursor_bounds.left() >= element.style.padding.left);
}

#[tokio::test]
async fn mounted_focused_field_requests_periodic_redraw_for_blinking() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("abc")).build(&mut build_ctx);
    let h = crate::test_redraw::test_redraw_harness();
    let mut rx = h.rx;
    let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), h.scheduler);

    // Focus must be set BEFORE on_mount so the blink state captures
    // `focused = true` when initialised and arms the first wake-up
    // background one-shot. After on_mount, focus arrives through event
    // handlers which call `state.set_focused` directly.
    focus(&element);
    element.on_mount(&mut mount_ctx);
    element.on_mount(&mut mount_ctx);
    let wait = duration_until_next_caret_blink_transition(element.blink_epoch, Instant::now())
        + Duration::from_millis(100);
    tokio::time::timeout(wait, rx.recv())
        .await
        .expect("focused text field should request blink redraw")
        .expect("redraw channel should stay open");
    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
        Instant::now(),
        mount_ctx.runtime_context().clone(),
    );
    element.on_unmount(&lifecycle_ctx);
}

#[tokio::test]
async fn typing_resets_blink_epoch_so_caret_stays_solid() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("")).build(&mut build_ctx);
    let h = crate::test_redraw::test_redraw_harness();
    let _rx = h.rx;
    let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), h.scheduler);

    element.on_mount(&mut mount_ctx);
    focus(&element);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pre_type_epoch = element.blink_epoch;

    element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert!(
        element.blink_epoch > pre_type_epoch,
        "typing should advance the blink epoch so the caret stays solid"
    );
    let alpha = element.caret_alpha_at(element.blink_epoch);
    assert!(
        (alpha - 1.0).abs() < 1e-4,
        "caret should be fully visible right after a reset, got {alpha}"
    );

    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
        Instant::now(),
        mount_ctx.runtime_context().clone(),
    );
    element.on_unmount(&lifecycle_ctx);
}

// ============================================================================
// Hover state and cursor tests
// ============================================================================
