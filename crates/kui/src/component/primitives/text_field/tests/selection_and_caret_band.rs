//! Selection-highlight and caret vertical geometry: both derive from the
//! text line band — the shaped line box anchored at the glyph origin,
//! intersected with the content box (the same clip the glyphs render
//! under). Mirrors Flutter's `RenderEditable` (caret height =
//! `preferredLineHeight`, selection boxes = line boxes) and Chromium's
//! line-box selection rects.
//!
//! The regression pinned here: a field squeezed below its intrinsic
//! height (content box shorter than the line box) used to anchor the
//! selection rect at the line-box top while clamping its HEIGHT to the
//! content box — eating the band exclusively from the bottom, where the
//! baseline and descenders live. Descender tails (p, y) and even
//! baseline-row pixels rendered below the highlight.

use super::support::*;

/// Field squeezed below intrinsic height (content box 10px < line box
/// 19.6px): every visible glyph pixel is inside the content box, so the
/// selection must cover exactly that band — clamped at the TOP and the
/// BOTTOM, not anchored at the overflowing line-box top.
#[test]
fn squeezed_selection_clamps_into_content_box_on_both_edges() {
    let binding = test_binding("spy");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    focus(&element);

    // Default style: font 14 (line box 14 x 1.4 = 19.6), vertical padding
    // 8 + 8. Tight 26 squeezes the content box to 10px: [8, 18].
    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 26.0)),
        &mut layout_ctx,
    );
    assert!(
        element.text_size.height > size.height - element.style.padding.vertical(),
        "precondition: the line box must overflow the content box"
    );

    element.on_event(
        &key_event_with_modifiers(Key::Character('a'), Some("a"), primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );
    assert_eq!(element.selection_range(), Some((0, 3)));

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let selection = selection_rects(&render_ctx.into_primitives(), element.style.selection_color)
        .into_iter()
        .next()
        .expect("selected field renders a selection rect");

    let content_top = element.style.padding.top;
    let content_bottom = size.height - element.style.padding.bottom;
    assert!(
        (selection.top() - content_top).abs() < 0.1,
        "selection top must clamp to the content box (expected {content_top}, got {})",
        selection.top()
    );
    assert!(
        (selection.bottom() - content_bottom).abs() < 0.1,
        "selection bottom must clamp to the content box so baseline + descender \
         pixels stay covered (expected {content_bottom}, got {})",
        selection.bottom()
    );
}

/// The caret and the selection highlight are the same affordance over
/// the same text — they must share one vertical band, or the two drift
/// apart (the caret used to span the content box while the selection
/// hung above it).
#[test]
fn selection_and_caret_share_one_vertical_band() {
    let binding = test_binding("spy");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 26.0)),
        &mut layout_ctx,
    );
    element.on_event(
        &key_event_with_modifiers(Key::Character('a'), Some("a"), primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let selection = selection_rects(&render_ctx.into_primitives(), element.style.selection_color)
        .into_iter()
        .next()
        .expect("selected field renders a selection rect");

    // Collapse the selection; the caret renders in the blink-on phase.
    element.selection_anchor = None;
    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let caret = cursor_rects(&render_ctx.into_primitives())
        .into_iter()
        .next()
        .expect("focused field renders a caret");

    assert!(
        (caret.top() - selection.top()).abs() < 0.1
            && (caret.height() - selection.height()).abs() < 0.1,
        "caret band [{}, {}] must equal selection band [{}, {}]",
        caret.top(),
        caret.bottom(),
        selection.top(),
        selection.bottom()
    );
}

/// Asymmetric vertical padding: the band is the visible slice of the
/// line box, so it lives inside the CONTENT box. The caret used to
/// center `size.height - padding.vertical()` in the full bounds,
/// drifting out of an asymmetrically-padded content box entirely.
#[test]
fn caret_stays_inside_asymmetrically_padded_content_box() {
    let binding = test_binding("spy");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = TextFieldStyle {
        padding: EdgeInsets::new(2.0, 10.0, 14.0, 10.0),
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(binding).style(style).build(&mut build_ctx);
    focus(&element);

    // Content box: [2, 12] inside a 26-tall field. Line box (19.6)
    // overflows it, so the visible band IS the content box.
    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 26.0)),
        &mut layout_ctx,
    );

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let caret = cursor_rects(&render_ctx.into_primitives())
        .into_iter()
        .next()
        .expect("focused field renders a caret");

    let content_top = element.style.padding.top;
    let content_bottom = size.height - element.style.padding.bottom;
    assert!(
        (caret.top() - content_top).abs() < 0.1,
        "caret top must sit at the content box top (expected {content_top}, got {})",
        caret.top()
    );
    assert!(
        (caret.bottom() - content_bottom).abs() < 0.1,
        "caret bottom must sit at the content box bottom (expected {content_bottom}, got {})",
        caret.bottom()
    );
}

/// Field TALLER than its line box: the band is the line box itself,
/// vertically centered — not the whole content box. Flutter's caret is
/// `preferredLineHeight` tall for the same reason: a caret (or
/// highlight) spanning a 44px content box around 19.6px text reads as
/// detached from the text it marks.
#[test]
fn tall_field_caret_is_line_box_height_centered_on_text() {
    let binding = test_binding("spy");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = TextFieldStyle {
        min_size: Size::new(180.0, 60.0),
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(binding).style(style).build(&mut build_ctx);
    focus(&element);

    // Content box: [8, 52] (44 tall) around a 19.6px line box.
    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let caret = cursor_rects(&render_ctx.into_primitives())
        .into_iter()
        .next()
        .expect("focused field renders a caret");

    let line_box = element.text_size.height;
    let expected_top = element.style.padding.top
        + (size.height - element.style.padding.vertical() - line_box) * 0.5;
    assert!(
        (caret.height() - line_box).abs() < 0.1,
        "caret must be line-box height (expected {line_box}, got {})",
        caret.height()
    );
    assert!(
        (caret.top() - expected_top).abs() < 0.1,
        "caret must center on the text line (expected top {expected_top}, got {})",
        caret.top()
    );
}

/// The unsqueezed selection contract, pinned alongside the squeezed
/// cases: in a tall field the highlight spans exactly the line box.
#[test]
fn tall_field_selection_spans_line_box() {
    let binding = test_binding("spy");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = TextFieldStyle {
        min_size: Size::new(180.0, 60.0),
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(binding).style(style).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(240.0, 60.0)),
        &mut layout_ctx,
    );
    element.on_event(
        &key_event_with_modifiers(Key::Character('a'), Some("a"), primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    let mut render_ctx = RenderContext::new();
    element.render_at(&mut render_ctx, size, element.blink_epoch);
    let selection = selection_rects(&render_ctx.into_primitives(), element.style.selection_color)
        .into_iter()
        .next()
        .expect("selected field renders a selection rect");

    let line_box = element.text_size.height;
    let expected_top = element.style.padding.top
        + (size.height - element.style.padding.vertical() - line_box) * 0.5;
    assert!(
        (selection.height() - line_box).abs() < 0.1,
        "selection must be line-box height (expected {line_box}, got {})",
        selection.height()
    );
    assert!(
        (selection.top() - expected_top).abs() < 0.1,
        "selection must center on the text line (expected top {expected_top}, got {})",
        selection.top()
    );
}

/// The IME area a field reports is the rectangle it draws its caret in, and
/// it follows the caret.
#[test]
fn the_ime_cursor_area_is_the_drawn_caret() {
    let binding = test_binding("spy");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    focus(&element);
    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 26.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, size);
    let drawn_caret = |element: &TextFieldElement| {
        let mut render_ctx = RenderContext::new();
        element.render_at(&mut render_ctx, size, element.blink_epoch);
        cursor_rects(&render_ctx.into_primitives())
            .into_iter()
            .next()
            .expect("a focused field renders its caret in the blink-on phase")
    };

    element.on_event(
        &key_event(Key::Named(NamedKey::Home), None),
        &EventContext::test_default(),
        bounds,
    );
    let home = Focusable::ime_cursor_area(&element, size).expect("a field has a caret");
    assert_eq!(
        home,
        drawn_caret(&element),
        "the IME area is the drawn caret"
    );

    element.on_event(
        &key_event(Key::Named(NamedKey::End), None),
        &EventContext::test_default(),
        bounds,
    );
    let end = Focusable::ime_cursor_area(&element, size).expect("a field has a caret");
    assert_eq!(
        end,
        drawn_caret(&element),
        "the IME area is the drawn caret"
    );
    assert!(
        end.left() > home.left(),
        "the area follows the caret: {home:?}, then {end:?}"
    );
}
