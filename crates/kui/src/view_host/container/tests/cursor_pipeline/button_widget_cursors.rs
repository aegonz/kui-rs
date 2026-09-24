//! Button + Checkbox + Switch cursor resolution.

use super::support::*;

#[test]
fn button_defaults_to_pointer_cursor_on_hover() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Run")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(12.0, 12.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "enabled buttons should expose the standard pointing-hand cursor",
    );
}

#[test]
fn disabled_button_defaults_to_not_allowed_cursor_on_hover() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Run").disabled(true)));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(12.0, 12.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::NotAllowed,
        "disabled buttons should match checkbox/switch disabled affordance",
    );
}

#[test]
fn button_cursor_can_be_overridden_or_inherited_in_pipeline() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(|| Box::new(Button::text("Run").cursor_style(CursorStyle::Crosshair)));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(12.0, 12.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
    );

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::text("Run")
                .inherit_cursor()
                .cursor(CursorStyle::ContextMenu),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(12.0, 12.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::ContextMenu,
        "buttons can opt out so ancestor cursor modifiers can win",
    );
}

#[test]
fn captured_cursor_at_changes_do_not_swallow_pending_os_update() {
    let id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || Box::new(CapturingCursorView { id }));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 20.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
    );
    container
        .interaction_state_mut()
        .acknowledge_cursor_change();

    assert!(container.handle_input(mouse_button(true, 20.0, 20.0)));
    assert_eq!(container.interaction_state().captured(), Some(id));

    container.handle_input(moved(90.0, 20.0));
    container.handle_input(moved(90.0, 20.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Move,
        "captured position-dependent cursors should still resolve during drag",
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "repeated captured resolution must not erase a pending cursor update",
    );
}

#[test]
fn cursor_refreshes_after_stationary_rebuild() {
    let (handle, tx) = test_runtime_and_channel();
    let use_pointer: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let use_pointer = Arc::clone(&use_pointer);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let binding = ctx.state(0, || false);
                    let cursor = if ctx.read(&binding).unwrap_or(false) {
                        CursorStyle::Pointer
                    } else {
                        CursorStyle::Crosshair
                    };
                    *use_pointer.lock() = Some(binding);
                    Box::new(RectView::new().size(120.0, 40.0).cursor(cursor))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 20.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
    );
    container
        .interaction_state_mut()
        .acknowledge_cursor_change();

    use_pointer
        .lock()
        .as_ref()
        .expect("binding should be captured")
        .set(true);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "rebuild/layout should refresh cursor without another MouseMoved event",
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "stationary cursor refresh should remain pending for WindowTask",
    );
}

#[test]
fn checkbox_label_text_resolves_to_pointer_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let checked = ctx.state(0, || false);
                Box::new(Checkbox::new(checked).with_label("Stay signed in"))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 48.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(32.0, 8.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "hovering clickable checkbox label text should show a pointing hand",
    );
}

#[test]
fn disabled_checkbox_label_text_resolves_to_not_allowed_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let checked = ctx.state(0, || false);
                Box::new(
                    Checkbox::new(checked)
                        .disabled(true)
                        .with_label("Stay signed in"),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 48.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(32.0, 8.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::NotAllowed,
    );
}

#[test]
fn switch_label_text_resolves_to_pointer_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let is_on = ctx.state(0, || false);
                Box::new(Switch::new(is_on).with_label("Live updates"))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 56.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(64.0, 12.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "hovering clickable switch label text should show a pointing hand",
    );
}

#[test]
fn disabled_switch_label_text_resolves_to_not_allowed_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let is_on = ctx.state(0, || false);
                Box::new(Switch::new(is_on).disabled(true).with_label("Live updates"))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 56.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(64.0, 12.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::NotAllowed,
    );
}
