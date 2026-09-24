//! Sizing under explicit parent constraints + environment ControlSize.

use super::support::*;

#[test]
fn button_with_fixed_height_ignores_exact_parent_constraint() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Slim").fixed_height(22.0);
    let mut element = button.build(&mut ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(200.0, 44.0)),
        &mut layout_ctx,
    );

    assert_eq!(size.height, 22.0);
}

#[test]
fn button_padding_yields_under_tight_exact_frame_so_label_is_not_clipped() {
    // A tight Exact(_, 22) frame is shorter than the default 16px vertical
    // padding + the text's ~16px natural height. The OLD behavior subtracted
    // the full padding first, leaving 22 - 16 = 6px for the label, which
    // clips the glyphs. The fix collapses padding under a tight frame so the
    // content keeps its natural size: outer stays 22, content height stays at
    // the text's natural ~16 (>= 14 for a default ~16px line).
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let mut element = Button::text("May")
        .style(ButtonStyle::default().fixed_size(34.0, 22.0))
        .build(&mut build_ctx);

    // The button itself is sized by a tight Exact proposal on both axes.
    // layout-v2: single-pass `layout` positions the child too, so the content
    // box is available via `child_bounds` right after layout.
    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(34.0, 22.0)),
        &mut layout_ctx,
    );

    // (a) The outer button honors the tight Exact frame.
    assert_eq!(size.height, 22.0, "outer height must honor Exact(22)");

    // (b) The label's content box keeps its natural height instead of being
    // floored to `22 - 16 = 6` by the default symmetric(16, 8) padding.
    let content_h = element.child_bounds[0].size.height;
    assert!(
        content_h >= 14.0,
        "content height must keep the text's natural ~16px, not be clipped to ~6px; got {content_h}"
    );
}

#[test]
fn button_keeps_full_padding_under_at_most_width_not_collapsed() {
    // Regression guard for the Exact-only collapse: an `AtMost` width must NOT
    // collapse horizontal padding — only a tight `Exact` frame does. The child
    // is measured against the padding-shrunk proposal as it always has been,
    // so the label keeps its full declared horizontal inset rather than
    // rendering flush against the button edge. (An interim iteration measured
    // the child against the full proposal on every axis, which collapsed
    // padding for AtMost too — this guards against reintroducing that.)
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let mut element = Button::text("May").build(&mut build_ctx);

    // Narrow AtMost width: a full-proposal measure would reserve only
    // `width - text` as padding (collapsing the 16px left inset); the correct
    // per-axis behavior keeps the full declared padding under AtMost.
    // layout-v2: single-pass `layout` positions the child; bounds read directly.
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(50.0, 60.0)),
        &mut layout_ctx,
    );

    // Default ButtonStyle padding is symmetric(16, 8) -> 16px left inset.
    let left_inset = element.child_bounds[0].origin.x;
    assert!(
        (left_inset - 16.0).abs() < 0.5,
        "AtMost width must keep the full 16px left padding (not collapse); got {left_inset}"
    );
}

#[test]
fn fill_child_keeps_full_padding_under_exact_width() {
    // A fill child (e.g. a fill-width row) must fill the *content* area, not
    // the whole frame: under an Exact width the declared padding is preserved,
    // not collapsed to zero. Regression guard — measuring every Exact axis at
    // full size let a fill child expand to the frame and eat the padding (the
    // client-app search-result row, a fill_width button with 8px padding, hit
    // exactly this). The fix only passes the full proposal for intrinsic
    // children; fill children keep the shrunk (content-area) measurement.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let mut element = Button::new(Spacer::default())
        .style(
            ButtonStyle::default()
                .fill_width()
                .padding(EdgeInsets::all(8.0))
                .min_size(Size::ZERO),
        )
        .build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions the child; bounds read directly.
    let _ = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 40.0)),
        &mut layout_ctx,
    );

    // Padding all(8) -> 8px left inset, content width = 200 - 16 = 184.
    let content = element.child_bounds[0];
    assert!(
        (content.origin.x - 8.0).abs() < 0.5,
        "fill child must keep 8px left padding under Exact width; got {}",
        content.origin.x
    );
    assert!(
        (content.size.width - 184.0).abs() < 0.5,
        "fill child content width must be frame - padding (200 - 16 = 184); got {}",
        content.size.width
    );
}

#[test]
fn button_with_content_height_returns_intrinsic_under_exact_parent() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Slim");
    let mut element = button.build(&mut ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );

    let baseline = ButtonStyle::default();
    assert!(
        size.height < 200.0,
        "Content sizing must not stretch to exact parent constraint, got {}",
        size.height
    );
    assert!(
        size.height >= baseline.min_size.height,
        "Content sizing must respect ButtonStyle::min_size, got {} < {}",
        size.height,
        baseline.min_size.height
    );
}

#[test]
fn button_with_fill_parent_height_does_stretch_to_exact_parent() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Fill").fill_height();
    let mut element = button.build(&mut ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(200.0, 44.0)),
        &mut layout_ctx,
    );

    assert_eq!(size.height, 44.0);
}

#[test]
fn button_paint_bounds_match_styled_height_inside_taller_parent() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Slim").fixed_height(22.0);
    let mut element = button.build(&mut ctx);
    let size = element.layout(
        BoxConstraints::tight(Size::new(200.0, 44.0)),
        &mut layout_ctx,
    );

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);
    let primitives = render_ctx.into_primitives();
    let bg = primitives
        .iter()
        .find_map(|prim| match prim {
            Primitive::Rect(rect) => Some(rect),
            _ => None,
        })
        .expect("button should render a background rect");

    assert_eq!(bg.bounds.size.height, 22.0);
}

#[test]
fn button_hit_test_uses_styled_height_inside_taller_parent() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let clicked = Arc::new(AtomicU32::new(0));
    let clicked_clone = clicked.clone();

    let button = Button::text("Slim")
        .fixed_size(200.0, 22.0)
        .on_click(move || {
            clicked_clone.fetch_add(1, Ordering::SeqCst);
        });
    let mut element = button.build(&mut ctx);
    let measured = element.layout(
        BoxConstraints::tight(Size::new(200.0, 44.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::new(Point::ZERO, measured);
    assert_eq!(measured.height, 22.0);
    assert_eq!(measured.width, 200.0);

    // y=30 is inside the 44-tall slot but outside the 22-tall button rect.
    let press_outside = element.on_event(
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 100.0,
            y: 30.0,
            modifiers: Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(press_outside, EventOutcome::ignored());
    assert!(!element.is_pressed());

    // y=10 is inside the 22-tall button rect.
    let (press_inside, session) = TestButtonPress::begin(
        &mut element,
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 100.0,
            y: 10.0,
            modifiers: Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );
    assert_eq!(press_inside.capture_target(), Some(element.id));
    assert!(element.is_pressed());

    session.end(
        &mut element,
        bounds,
        Point::new(100.0, 10.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert_eq!(clicked.load(Ordering::SeqCst), 1);
}

fn env_with_control_size(size: ControlSize) -> Environment {
    let mut env = Environment::new();
    env.insert(Arc::new(TestControlTheme) as Arc<dyn KuiControlTheme>);
    env.insert(size);
    env
}

/// Each rung's actual rendered height is `max(min_size.height, font_size *
/// line_height + padding.vertical())`. With KUI's default 1.4 line height,
/// the four rungs land in disjoint height buckets we can test against.
fn expected_height_for(rung: ControlSize) -> f32 {
    let intrinsic = rung.font_size() * 1.4 + rung.padding().vertical();
    intrinsic.max(rung.min_size().height)
}

fn assert_button_height_matches_rung(actual: f32, expected_rung: ControlSize, label: &str) {
    let expected = expected_height_for(expected_rung);
    assert!(
        (actual - expected).abs() < 0.5,
        "{label} should yield {expected:?}-rung height ({expected:.1}), got {actual:.1}",
    );
}

#[test]
fn button_picks_up_environment_control_size_small() {
    let env = env_with_control_size(ControlSize::Small);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Hi");
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    assert_button_height_matches_rung(size.height, ControlSize::Small, "env=Small");
}

#[test]
fn button_picks_up_environment_control_size_large() {
    let env = env_with_control_size(ControlSize::Large);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Hi");
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    assert_button_height_matches_rung(size.height, ControlSize::Large, "env=Large");
}

#[test]
fn button_explicit_control_size_wins_over_environment() {
    let env = env_with_control_size(ControlSize::Mini);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Env says Mini, but the builder pin is Large — pinning wins.
    let button = Button::text("Hi").control_size(ControlSize::Large);
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    assert_button_height_matches_rung(
        size.height,
        ControlSize::Large,
        "explicit .control_size(Large)",
    );
}

#[test]
fn button_with_hstack_content_does_not_stretch_to_exact_parent_height() {
    // Reproduces the client-app top-bar layout button after the Mini->Small
    // migration. Content is an HStack of icon + text + text (no inner
    // frame_height), wrapped in a Button styled with colors only.
    // Env carries `ControlSize::Small`; the parent (top bar) proposes
    // `Exact(_, 44)` to the button. The button must return Small's rung
    // height (~28) NOT 44.
    let env = env_with_control_size(ControlSize::Small);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::new(
        HStack::new((
            SymbolView::new(test_icon()).size(12.0, 12.0),
            TextView::new("Layout").font_size(11.0),
            TextView::new("v").font_size(9.0),
        ))
        .spacing(4.0),
    );
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(220.0, 44.0)),
        &mut layout_ctx,
    );

    // `Small.min_size().height` is 28; intrinsic content (font 11 + 6/6
    // padding) is also ~28, so the button should land somewhere in
    // [28, 30) — but NEVER stretch to the parent's 44.
    assert!(
        size.height < 32.0,
        "Button with HStack content must not stretch to parent's Exact(_, 44); got {}",
        size.height
    );
}

#[test]
fn density_compact_shifts_environment_control_size_down_one_rung() {
    let mut env = Environment::new();
    env.insert(Arc::new(TestControlTheme) as Arc<dyn KuiControlTheme>);
    env.insert(ControlSize::Regular);
    env.insert(crate::environment::Density::Compact);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Hi");
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

    // Compact shifts Regular -> Small.
    assert_button_height_matches_rung(
        size.height,
        ControlSize::Small,
        "env=Regular + Density::Compact",
    );
}
