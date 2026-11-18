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

/// The focused text field's caret, in window coordinates, is the area the
/// OS input method opens its candidate window at, and it follows the text
/// the field takes.
#[test]
fn focused_text_field_reports_its_caret_as_the_ime_cursor_area() {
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
    assert_eq!(
        container.focused_ime_cursor_area(),
        None,
        "nothing is focused yet"
    );

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 50.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let focused = container
        .interaction_state()
        .focused()
        .expect("clicking the text field focuses it");
    let field = container
        .element_bounds(focused)
        .expect("the field is laid out");
    let before = container
        .focused_ime_cursor_area()
        .expect("a focused text field has a caret");
    assert!(
        field.contains_rect(&before),
        "the caret {before:?} lies in the field {field:?}"
    );

    container.handle_input(InputEvent::ImeCommit {
        text: "abc".to_owned(),
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let after = container
        .focused_ime_cursor_area()
        .expect("the field is still focused");
    assert!(
        after.left() > before.left(),
        "the area follows the committed text: {before:?}, then {after:?}"
    );
    assert_eq!(
        (after.top(), after.height()),
        (before.top(), before.height()),
        "on the same line"
    );
}

#[test]
fn focused_button_reports_no_ime_cursor_area() {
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
    container.rebuild();
    container.layout();
    assert!(
        container.interaction_state().focused().is_some(),
        "clicking the button focuses it"
    );
    assert_eq!(
        container.focused_ime_cursor_area(),
        None,
        "a button has no caret"
    );
}

/// A text field in a modal overlay reports its caret in window
/// coordinates: the overlay lives in the unified tree, so the focus path
/// reaches it and the overlay's offset is added.
#[test]
fn modal_text_field_reports_its_caret_in_window_coordinates() {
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
    container.rebuild();
    container.layout();
    let focused = container
        .interaction_state()
        .focused()
        .expect("clicking the modal text field focuses it");
    let field = container
        .element_bounds(focused)
        .expect("the field is laid out");
    let caret = container
        .focused_ime_cursor_area()
        .expect("a focused text field in an overlay has a caret");
    assert!(
        field.contains_rect(&caret),
        "the caret {caret:?} lies in the field {field:?}, in window coordinates"
    );
}

/// A focused text field inside a scrolled view reports its caret where it
/// is drawn: the scroll view's cached content bounds carry the offset, so
/// the caret moves up with the content.
#[test]
fn a_text_field_in_a_scrolled_view_reports_its_scrolled_caret() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    crate::composites::ScrollView::vertical(
                        VStack::new((
                            RectView::new().size(300.0, 80.0),
                            TextField::new(value).placeholder("Name"),
                            RectView::new().size(300.0, 2000.0),
                        ))
                        .spacing(0.0)
                        .alignment(crate::layout::HorizontalAlignment::Leading),
                    )
                    .scrollbar_visibility(crate::composites::ScrollbarVisibility::Hidden)
                    .frame_size(300.0, 200.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 95.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert!(
        container.focused_element_accepts_text_input(),
        "clicking the text field focuses it"
    );
    let before = container
        .focused_ime_cursor_area()
        .expect("a focused text field has a caret");

    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -30.0 },
        x: 50.0,
        y: 150.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let focused = container
        .interaction_state()
        .focused()
        .expect("still focused");
    let field = container
        .element_bounds(focused)
        .expect("the field is laid out");
    let after = container
        .focused_ime_cursor_area()
        .expect("the scrolled field still has a caret");
    assert!(
        after.top() < before.top(),
        "the caret moves up with the content: {before:?}, then {after:?}"
    );
    assert_eq!(after.left(), before.left(), "and not sideways");
    assert!(
        field.contains_rect(&after),
        "the caret {after:?} lies in the scrolled field {field:?}"
    );
}
