//! Tests for `FocusState::blur_on_outside_press` (Phase 0 of the unified
//! overlay-route plan).
//!
//! The framework primitive: when a focusable element opts in via
//! `focused.blur_on_outside_press()`, presses landing outside its bounds
//! while focused clear focus (firing `FocusLost`), instead of preserving
//! it per the default "press on non-focusable does NOT blur" policy. This
//! is the kui-side primitive replacing the workaround in client-app's
//! search box where the popup's `on_dismiss` was used as a focus-blur
//! channel.

use super::*;

fn empty_input_modifiers() -> crate::input::Modifiers {
    crate::input::Modifiers::default()
}

fn press_at(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: empty_input_modifiers(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: empty_input_modifiers(),
        timestamp: EventTimestamp::now(),
    });
}

#[test]
fn outside_press_blurs_focused_field_when_opt_in() {
    let (handle, tx) = test_runtime_and_channel();

    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                let focused = ctx.focus(1);
                focused.blur_on_outside_press();
                Box::new(
                    TextField::new(value)
                        .placeholder("Search")
                        .focus_state(focused),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    // Tall container so a (10, 10) press hits the field at the top and
    // a (200, 200) press lands well below it. The field fills the
    // container width but is intrinsically short.
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    press_at(&mut container, 10.0, 10.0);
    assert!(
        container.focus_manager().focused().is_some(),
        "field should be focused after press on it"
    );

    press_at(&mut container, 200.0, 200.0);

    assert!(
        container.focus_manager().focused().is_none(),
        "field with blur_on_outside_press enabled should blur on a press \
         outside its bounds; this is the Phase-0 primitive that replaces \
         the client-app search-box .on_dismiss → request_blur workaround"
    );
}

#[test]
fn outside_press_preserves_focus_when_opt_out() {
    // Control test: WITHOUT calling blur_on_outside_press, the default
    // behavior remains "press on non-focusable does NOT blur" — matching
    // DOM, AppKit, SwiftUI, etc.
    let (handle, tx) = test_runtime_and_channel();

    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                let focused = ctx.focus(1);
                // Note: NO call to blur_on_outside_press().
                Box::new(
                    TextField::new(value)
                        .placeholder("Search")
                        .focus_state(focused),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    press_at(&mut container, 10.0, 10.0);
    assert!(container.focus_manager().focused().is_some());

    // (200, 200) is outside the natural-height TextField but inside the
    // 400x400 container. Without opt-in, kui's default "preserve focus
    // on non-focusable hit" wins.
    press_at(&mut container, 200.0, 200.0);

    assert!(
        container.focus_manager().focused().is_some(),
        "without blur_on_outside_press, default behavior keeps focus on \
         press over non-focusable elements"
    );
}

#[test]
fn inside_press_does_not_blur_focused_field() {
    // Pressing inside the focused field's own bounds must not blur it,
    // even with blur_on_outside_press enabled.
    let (handle, tx) = test_runtime_and_channel();

    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                let focused = ctx.focus(1);
                focused.blur_on_outside_press();
                Box::new(
                    TextField::new(value)
                        .placeholder("Search")
                        .focus_state(focused),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 60.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    press_at(&mut container, 10.0, 10.0);
    assert!(container.focus_manager().focused().is_some());

    // Press inside the field again — should not blur.
    press_at(&mut container, 50.0, 15.0);
    assert!(
        container.focus_manager().focused().is_some(),
        "inside press must keep focus even with blur_on_outside_press enabled"
    );
}

#[test]
fn attached_popup_press_does_not_blur_focused_field() {
    // Phase 2 — when a popup declares itself a focus region for the
    // focused field, presses inside the popup's content should NOT
    // blur the field, even though they're outside the field's own
    // bounds. Pair: `focused.blur_on_outside_press()` on the field +
    // `.attaches_focus(focused)` on the popup.
    let (handle, tx) = test_runtime_and_channel();

    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                let focused = ctx.focus(1);
                focused.blur_on_outside_press();
                let is_focused = ctx.read(&focused);
                let popup_focus = focused.clone();
                Box::new(
                    TextField::new(value)
                        .placeholder("Search")
                        .focus_state(focused)
                        .with_popup(is_focused, || {
                            RectView::new()
                                .fill(Color::rgb(50, 50, 50))
                                .frame_size(160.0, 80.0)
                        })
                        .attaches_focus(popup_focus)
                        .placement(crate::overlay::Placement::BottomStart),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // Focus the field — this also mounts the popup.
    press_at(&mut container, 10.0, 10.0);
    assert!(
        container.focus_manager().focused().is_some(),
        "field must be focused after the initial press on it"
    );

    // Re-layout so the popup's bounds are written into the layer's
    // entry and into id_to_bounds.
    container.rebuild();
    container.layout();
    assert!(
        container.focus_manager().focused().is_some(),
        "the rebuild that follows focus must not blur the field"
    );

    // Press inside the popup content. The TextField intrinsic height
    // hovers around the standard control rung, so the popup lives well
    // below y=10. Pick a point that is unambiguously outside the
    // field's own bounds but inside the popup's anchored content.
    press_at(&mut container, 30.0, 80.0);
    assert!(
        container.focus_manager().focused().is_some(),
        "press inside an attached popup must NOT blur the field — the \
         popup extends the field's owned region"
    );

    // Press truly outside both field and popup → field must blur.
    press_at(&mut container, 350.0, 350.0);
    assert!(
        container.focus_manager().focused().is_none(),
        "press outside both field and attached popup must blur the field"
    );
}

#[test]
fn press_on_other_focusable_transfers_focus_naturally() {
    // When the press hits a different focusable element, normal focus
    // shift behavior takes over — outside-press blur is irrelevant to
    // this path because the new focusable's set_focus already replaces
    // the old. This test guards against the regression of accidentally
    // double-clearing focus on a same-press-different-focusable.
    let (handle, tx) = test_runtime_and_channel();

    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value_a = ctx.state(0, String::new);
                let value_b = ctx.state(1, String::new);
                let focused_a = ctx.focus(2);
                focused_a.blur_on_outside_press();
                let focused_b = ctx.focus(3);
                focused_b.blur_on_outside_press();
                Box::new(VStack::new((
                    TextField::new(value_a)
                        .placeholder("A")
                        .focus_state(focused_a)
                        .frame_size(160.0, 34.0),
                    TextField::new(value_b)
                        .placeholder("B")
                        .focus_state(focused_b)
                        .frame_size(160.0, 34.0),
                )))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 200.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // Click field A (top of the VStack).
    press_at(&mut container, 10.0, 10.0);
    let focused_id_a = container
        .focus_manager()
        .focused()
        .map(|f| f.element_id)
        .expect("A should be focused");

    // Click field B (laid out below A in the VStack — y = 50 is past
    // A's 34-pixel bottom edge).
    press_at(&mut container, 10.0, 50.0);
    let focused_id_b = container
        .focus_manager()
        .focused()
        .map(|f| f.element_id)
        .expect("B should be focused");

    assert_ne!(
        focused_id_a, focused_id_b,
        "clicking on field B should transfer focus from A to B"
    );
}
