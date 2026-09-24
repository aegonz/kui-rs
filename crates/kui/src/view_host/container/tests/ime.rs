//! IME interest (audit C-004): the host must be able to answer "does the
//! focused element accept text input" so the window task can enable
//! OS-level IME (`winit::Window::set_ime_allowed`) exactly while a text
//! input is focused. Without that call the platform never delivers
//! `Ime::*` events and the entire composition pipeline is dead code —
//! CJK and dead-key input cannot work.

use super::*;

#[test]
fn focused_text_field_reports_text_input_interest() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(TextField::new(value).placeholder("Name"))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(
        !container.focused_element_accepts_text_input(),
        "no focus yet — IME must stay disabled"
    );

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 50.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.interaction_state().focused().is_some(),
        "clicking the text field must focus it"
    );

    assert!(
        container.focused_element_accepts_text_input(),
        "a focused text field must report text-input interest"
    );
}

#[test]
fn focused_button_reports_no_text_input_interest() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(move || Box::new(Button::new(TextView::new("Save")).on_click(|| {})));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 20.0,
        y: 15.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        !container.focused_element_accepts_text_input(),
        "button focus must not report text-input interest"
    );
}

#[test]
fn modal_text_field_reports_text_input_interest_through_overlay_tree() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let email = ctx.state(0, String::new);
                Box::new(Empty.with_modal(true, move || {
                    TextField::new(email.clone()).placeholder("Email")
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    let overlay_bounds = container.overlay_layer().expect("layer").entries()[0]
        .bounds
        .expect("overlay laid out");
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: overlay_bounds.right() - 10.0,
        y: overlay_bounds.origin.y + 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.interaction_state().focused().is_some(),
        "clicking the modal text field must focus it"
    );

    assert!(
        container.focused_element_accepts_text_input(),
        "a focused text field inside an overlay must report text-input interest"
    );
}
