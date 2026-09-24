//! Modal cursor + mouse-left + host-pointer-entered invalidation.

use super::support::*;

#[test]
fn modal_text_field_resolves_to_text_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(Empty.with_modal(true, move || {
                    TextField::new(value.clone()).placeholder("Email")
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let overlay_bounds = container.overlay_layer().expect("layer").entries()[0]
        .bounds
        .expect("overlay laid out");
    // Inside the modal, well clear of the right-edge reveal toggle.
    let pos_x = overlay_bounds.origin.x + 20.0;
    let pos_y = overlay_bounds.origin.y + 17.0;
    container.handle_input(moved(pos_x, pos_y));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
        "TextField inside a modal must drive the I-beam cursor — \
         the host's cursor-resolution path must consult overlay hover",
    );
}

#[test]
fn cursor_outside_main_tree_text_field_falls_back_to_default() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(Padding::new(
                    TextField::new(value.clone()).frame_size(120.0, 34.0),
                    40.0,
                ))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Inside the padding, before the text field starts.
    container.handle_input(moved(5.0, 5.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
        "padding around the field should not pick up the I-beam",
    );
}

#[test]
fn modal_text_field_cursor_clears_when_pointer_moves_off() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(Empty.with_modal(true, move || {
                    TextField::new(value.clone()).placeholder("Email")
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let overlay_bounds = container.overlay_layer().expect("layer").entries()[0]
        .bounds
        .expect("overlay laid out");
    container.handle_input(moved(
        overlay_bounds.origin.x + 20.0,
        overlay_bounds.origin.y + 17.0,
    ));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
    );

    // Move off the text field but stay over the modal backdrop. The
    // I-beam must clear; a blocking modal's cursor is `Default` over
    // empty backdrop, not the previous I-beam.
    container.handle_input(moved(5.0, 5.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
        "cursor must clear when the pointer leaves the text field",
    );
}

#[test]
fn mouse_left_clears_cursor_position_and_requests_default_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value.clone())
                        .placeholder("Email")
                        .frame_size(200.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 17.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
    );
    container
        .interaction_state_mut()
        .acknowledge_cursor_change();

    container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.interaction_state().cursor_position().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "clearing a non-default cursor should stay pending for WindowTask",
    );
}

#[test]
fn host_pointer_entered_invalidates_stale_cursor_target() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Retry")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(12.0, 12.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
    );
    assert!(container.interaction_state().hovered().is_some());
    container
        .interaction_state_mut()
        .acknowledge_cursor_change();

    assert!(container.handle_input(InputEvent::WindowPointerEntered {
        timestamp: EventTimestamp::now(),
    }));

    assert!(container.interaction_state().cursor_position().is_none());
    assert!(container.interaction_state().hovered().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
        "host re-entry without a fresh MouseMoved must not preserve a stale button cursor",
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "WindowTask should apply the default cursor after host re-entry",
    );
}

#[test]
fn host_pointer_entered_invalidates_stale_cursor_position_without_hover() {
    let mut container = test_container();
    container
        .interaction_state_mut()
        .set_cursor_position(Some(Point::new(24.0, 24.0)));

    assert!(container.handle_input(InputEvent::WindowPointerEntered {
        timestamp: EventTimestamp::now(),
    }));

    assert!(container.interaction_state().cursor_position().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
    );
}

#[test]
fn host_pointer_entered_without_stale_cursor_state_is_ignored() {
    let mut container = test_container();

    assert!(!container.handle_input(InputEvent::WindowPointerEntered {
        timestamp: EventTimestamp::now(),
    }));

    assert!(container.interaction_state().cursor_position().is_none());
    assert!(container.interaction_state().hovered().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "host re-entry should reapply the default cursor even when KUI has no stale logical target",
    );
}

#[test]
fn host_pointer_entered_waits_for_fresh_move_to_revalidate_cursor_target() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value.clone())
                        .placeholder("Email")
                        .frame_size(200.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 17.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
    );

    container.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
    );

    assert!(!container.handle_input(InputEvent::WindowPointerEntered {
        timestamp: EventTimestamp::now(),
    }));

    assert!(container.interaction_state().cursor_position().is_none());
    assert!(container.interaction_state().hovered().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
        "host re-entry must wait for a fresh MouseMoved before hit-testing",
    );

    container.handle_input(moved(20.0, 17.0));

    assert_eq!(
        container.interaction_state().cursor_position(),
        Some(Point::new(20.0, 17.0)),
    );
    assert!(container.interaction_state().hovered().is_some());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
        "a fresh MouseMoved after host re-entry restores the element cursor",
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "WindowTask should apply the revalidated text cursor",
    );
}
