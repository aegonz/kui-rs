//! Text field interaction: keyboard input, mouse drag selection, caret advancement.

use super::*;

#[test]
fn test_modal_text_field_receives_keyboard_after_click_through_container() {
    let (handle, tx) = test_runtime_and_channel();
    let email_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let email_binding = email_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let email = ctx.state(0, String::new);
                    *email_binding.lock() = Some(email.clone());
                    Box::new(Empty.with_modal(true, move || {
                        TextField::new(email.clone()).placeholder("Email")
                    }))
                })
            }))
        }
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
    container.handle_input(keyboard_text_event("a"));

    assert!(
        container.needs_layout(),
        "typing in a modal text field must immediately invalidate layout for caret metrics"
    );
    assert!(container.rebuild());
    assert!(
        container.needs_layout(),
        "typing in a modal text field must invalidate overlay layout so caret metrics update"
    );
    container.layout();

    let value = email_binding
        .lock()
        .as_ref()
        .expect("email binding should be captured")
        .unwrap_get();
    assert_eq!(value, "a");

    let overlay_bounds = container.overlay_layer().expect("layer").entries()[0]
        .bounds
        .expect("overlay laid out");
    let cursor = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("typed text should leave a rendered caret");
    assert!(
        cursor.origin.x > overlay_bounds.origin.x + 10.0,
        "caret should render to the right of the typed character after layout"
    );
}

#[test]
fn test_modal_text_field_arrow_and_select_all_update_rendered_caret_and_selection() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "abcd".to_string());
                Box::new(Empty.with_modal(true, move || TextField::new(value.clone())))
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

    let cursor_at_end = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("focused modal text field should render a caret");

    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::ArrowLeft),
        PhysicalKey::Code(PhysicalKeyCode::ArrowLeft),
        Modifiers::empty(),
    ));
    let cursor_after_arrow = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("arrow key should keep the caret visible");

    assert!(
        cursor_after_arrow.origin.x < cursor_at_end.origin.x,
        "arrow-left should move the rendered caret left"
    );

    container.handle_input(keyboard_key_event(
        Key::Unidentified,
        PhysicalKey::Code(PhysicalKeyCode::KeyA),
        primary_shortcut_modifiers(),
    ));
    let primitives = container.render();
    let selection_color = Color::rgba(0x89, 0xb4, 0xfa, 0x66);

    assert!(
        !rects_with_fill(primitives, selection_color).is_empty(),
        "primary shortcut + A should render a text selection"
    );
    assert!(
        cursor_rects(primitives).is_empty(),
        "selected text should hide the insertion caret"
    );
}

#[test]
fn test_text_field_mouse_drag_selects_through_container_capture() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "abcd".to_string());
                Box::new(TextField::new(value.clone()).frame_size(160.0, 34.0))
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

    let style = TextFieldStyle::default();
    let start_x = style.padding.left + 1.0;
    let y = 17.0;

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: start_x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.handle_input(InputEvent::MouseMoved {
        x: 300.0,
        y,
        timestamp: EventTimestamp::now(),
    }));

    assert_eq!(
        rects_with_fill(container.render(), style.selection_color).len(),
        1,
        "dragging beyond the field bounds should keep routing to the captured TextField",
    );

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 300.0,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
}

#[test]
fn test_text_field_selection_survives_mouse_left_while_captured() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "abcdef".to_string());
                Box::new(TextField::new(value.clone()).frame_size(160.0, 34.0))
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

    let style = TextFieldStyle::default();
    let char_width = style.font_size * 0.6;
    let start_x = style.padding.left + 1.0;
    let y = 17.0;

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: start_x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.handle_input(InputEvent::MouseMoved {
        x: 300.0,
        y,
        timestamp: EventTimestamp::now(),
    }));
    let full_selection_width = rects_with_fill(container.render(), style.selection_color)
        .into_iter()
        .next()
        .expect("dragging right should render a text selection")
        .width();

    assert!(container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.handle_input(InputEvent::MouseMoved {
        x: style.padding.left + char_width * 2.1,
        y,
        timestamp: EventTimestamp::now(),
    }));

    let updated_selection_width = rects_with_fill(container.render(), style.selection_color)
        .into_iter()
        .next()
        .expect("capture should keep selection active after MouseLeft")
        .width();
    assert!(
        updated_selection_width < full_selection_width,
        "captured TextField should keep receiving MouseMoved after MouseLeft",
    );

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: style.padding.left + char_width * 2.1,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
}

#[test]
fn test_text_field_drag_selects_when_pointer_moves_vertically_outside() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "abcdef".to_string());
                Box::new(TextField::new(value.clone()).frame_size(160.0, 34.0))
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

    let style = TextFieldStyle::default();
    let char_width = style.font_size * 0.6;
    let start_x = style.padding.left + 1.0;

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: start_x,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.handle_input(InputEvent::MouseMoved {
        x: style.padding.left + char_width * 4.1,
        y: -80.0,
        timestamp: EventTimestamp::now(),
    }));

    assert_eq!(
        rects_with_fill(container.render(), style.selection_color).len(),
        1,
        "captured TextField selection should use x even when y leaves the input",
    );

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: style.padding.left + char_width * 4.1,
        y: -80.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
}

#[test]
fn test_text_field_drag_capture_survives_rebuild_between_press_and_move() {
    let (handle, tx) = test_runtime_and_channel();
    let widened = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let widened = widened.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || "abcdef".to_string());
                    let width = if widened.load(Ordering::Relaxed) {
                        180.0
                    } else {
                        160.0
                    };
                    Box::new(TextField::new(value.clone()).frame_size(width, 34.0))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    let style = TextFieldStyle::default();
    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: style.padding.left + 1.0,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.interaction_state().captured().is_some());

    widened.store(true, Ordering::Relaxed);
    mark_fixture_root_dirty(&mut container);
    assert!(container.rebuild());
    container.layout();
    assert!(
        container.interaction_state().captured().is_some(),
        "rebuild/layout between press and move must preserve pointer capture",
    );

    assert!(container.handle_input(InputEvent::MouseMoved {
        x: 300.0,
        y: 17.0,
        timestamp: EventTimestamp::now(),
    }));
    assert_eq!(
        rects_with_fill(container.render(), style.selection_color).len(),
        1,
        "captured TextField should keep selecting after a rebuild moves its path",
    );

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 300.0,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
}

#[test]
fn test_text_field_drag_selection_auto_scrolls_while_stationary_outside_edge() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "abcdefghijklmnopqrstuvwxyz".to_string());
                Box::new(TextField::new(value.clone()).frame_size(120.0, 34.0))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let start = std::time::Instant::now();
    container.set_animation_time(start);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    let style = TextFieldStyle::default();
    let char_width = style.font_size * 0.6;
    let anchor_x = style.padding.left + char_width * 8.1;
    let outside_x = 120.0 - style.padding.right + 24.0;

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: style.padding.left + 1.0,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: style.padding.left + 1.0,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Home),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    )));

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: anchor_x,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.scheduler().registration_stats().layout > 0);
    assert!(container.handle_input(InputEvent::MouseMoved {
        x: outside_x,
        y: 17.0,
        timestamp: EventTimestamp::now(),
    }));

    let selection_before = rects_with_fill(container.render(), style.selection_color)
        .into_iter()
        .next()
        .expect("initial drag should render a clipped text selection")
        .width();

    // Each slot fires the autoscroll's Layout-lane registration before
    // layout, as the host does: the firing re-lays the field alone
    // (PERF-06), and that layout advances the autoscroll.
    for elapsed in [16, 66] {
        let at = start + std::time::Duration::from_millis(elapsed);
        container.set_animation_time(at);
        let fired = container.scheduler().fire_at(at);
        container.scheduler().recycle(fired);
        container.layout();
    }

    let selection_after = rects_with_fill(container.render(), style.selection_color)
        .into_iter()
        .next()
        .expect("stationary outside-edge drag should keep rendering selection")
        .width();
    assert!(
        selection_after > selection_before,
        "selection should continue extending while the captured pointer is stationary past the field edge",
    );

    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: outside_x,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.scheduler().registration_stats().layout == 0);
}

#[test]
fn test_modal_text_field_inside_vstack_advances_caret_after_typing() {
    // Real-world setup: TextField inside a VStack inside a modal.
    // Verifies that typing causes the text field's layout (and caret offsets)
    // to be recomputed despite layout caching in the parent stack.
    let (handle, tx) = test_runtime_and_channel();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    let value_for_modal = value.clone();
                    Box::new(Empty.with_modal(true, move || {
                        VStack::new((TextField::new(value_for_modal.clone()).placeholder("Email"),))
                    }))
                })
            }))
        }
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
        x: overlay_bounds.origin.x + 20.0,
        y: overlay_bounds.origin.y + 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    let cursor_before = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("focused modal text field should render a caret");

    container.handle_input(keyboard_text_event("a"));
    container.rebuild();
    container.layout();

    let value = value_binding
        .lock()
        .as_ref()
        .expect("binding should be captured")
        .unwrap_get();
    assert_eq!(value, "a");

    let cursor_after = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("typed text should leave a rendered caret");

    assert!(
        cursor_after.origin.x > cursor_before.origin.x,
        "caret should advance to the right of the typed character (before={}, after={})",
        cursor_before.origin.x,
        cursor_after.origin.x
    );
}

#[test]
fn test_modal_text_field_with_full_wrappers_advances_caret_after_typing() {
    // Mimic sign_in_modal exactly:
    //   VStack(...).padding(14.0).frame_width(360.0).background(RectView)
    // Verifies that all the wrapper elements (Background/Frame/Padding) and
    // the StackElement layout cache do not prevent the text field's caret
    // offsets from being recomputed after typing.
    let (handle, tx) = test_runtime_and_channel();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    let value_for_modal = value.clone();
                    Box::new(Empty.with_modal(true, move || {
                        VStack::new((TextField::new(value_for_modal.clone()).placeholder("Email"),))
                            .padding(14.0)
                            .frame_width(360.0)
                            .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    }))
                })
            }))
        }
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
    // Click on the text field (somewhere in the middle of the modal)
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: overlay_bounds.origin.x + 30.0,
        y: overlay_bounds.origin.y + 25.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    let cursor_before = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("focused modal text field should render a caret");

    container.handle_input(keyboard_text_event("a"));
    container.rebuild();
    container.layout();

    let value = value_binding
        .lock()
        .as_ref()
        .expect("binding should be captured")
        .unwrap_get();
    assert_eq!(value, "a");

    let cursor_after = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("typed text should leave a rendered caret");

    assert!(
        cursor_after.origin.x > cursor_before.origin.x,
        "caret should advance to the right of the typed character (before={}, after={})",
        cursor_before.origin.x,
        cursor_after.origin.x
    );
}

#[test]
fn test_modal_text_field_inside_animated_opacity_does_not_dismiss_on_click() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let dismissed = Arc::clone(&dismissed);
        let value_binding = Arc::clone(&value_binding);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    let value_for_modal = value.clone();
                    let dismissed = Arc::clone(&dismissed);
                    Box::new(
                        Empty
                            .with_modal(true, move || {
                                VStack::new((
                                    TextField::new(value_for_modal.clone()).placeholder("Email"),
                                ))
                                .padding(14.0)
                                .frame_width(360.0)
                                .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                                .animated_opacity(
                                    1.0,
                                    crate::animation::AnimationSpec::tween(
                                        std::time::Duration::from_millis(160),
                                        crate::animation::Curve::EaseOut,
                                    ),
                                )
                                .initial_opacity(0.0)
                            })
                            .on_dismiss(move || {
                                dismissed.store(true, Ordering::SeqCst);
                            }),
                    )
                })
            }))
        }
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
    let click_x = overlay_bounds.origin.x + 30.0;
    let click_y = overlay_bounds.origin.y + 25.0;
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: click_x,
        y: click_y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: click_x,
        y: click_y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        !dismissed.load(Ordering::SeqCst),
        "clicking the animated modal text field must not be treated as a backdrop click"
    );
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay(),
        "modal should remain mounted after clicking inside the animated opacity wrapper"
    );
    assert!(
        cursor_rects(container.render())
            .into_iter()
            .next()
            .is_some(),
        "clicking the text field should focus it and render a caret"
    );

    container.handle_input(keyboard_text_event("a"));
    container.rebuild();
    container.layout();

    let value = value_binding
        .lock()
        .as_ref()
        .expect("binding should be captured")
        .unwrap_get();
    assert_eq!(value, "a");
}

#[test]
fn test_modal_text_field_caret_advances_on_consecutive_typing() {
    // Reproduces the real-world bug: caret stops advancing after the first
    // character because the modal's StackElement layout cache hits on
    // subsequent typings (proposal stays stable once the modal sizes itself).
    let (handle, tx) = test_runtime_and_channel();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    let value_for_modal = value.clone();
                    Box::new(Empty.with_modal(true, move || {
                        VStack::new((TextField::new(value_for_modal.clone()).placeholder("Email"),))
                            .padding(14.0)
                            .frame_width(360.0)
                            .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    }))
                })
            }))
        }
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
        x: overlay_bounds.origin.x + 30.0,
        y: overlay_bounds.origin.y + 25.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    // Type 'a' (first character)
    container.handle_input(keyboard_text_event("a"));
    container.rebuild();
    container.layout();
    let cursor_after_a = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("typed 'a' should leave a rendered caret");

    // Type 'b' (second character)
    container.handle_input(keyboard_text_event("b"));
    container.rebuild();
    container.layout();
    let cursor_after_ab = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("typed 'ab' should leave a rendered caret");

    // Type 'c' (third character)
    container.handle_input(keyboard_text_event("c"));
    container.rebuild();
    container.layout();
    let cursor_after_abc = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("typed 'abc' should leave a rendered caret");

    let value = value_binding
        .lock()
        .as_ref()
        .expect("binding should be captured")
        .unwrap_get();
    assert_eq!(value, "abc");

    // Each subsequent character should advance the caret
    assert!(
        cursor_after_ab.origin.x > cursor_after_a.origin.x,
        "caret should advance after typing 'b' (after_a={}, after_ab={})",
        cursor_after_a.origin.x,
        cursor_after_ab.origin.x
    );
    assert!(
        cursor_after_abc.origin.x > cursor_after_ab.origin.x,
        "caret should advance after typing 'c' (after_ab={}, after_abc={})",
        cursor_after_ab.origin.x,
        cursor_after_abc.origin.x
    );
}

#[test]
fn test_modal_text_field_arrow_keys_move_caret_inside_vstack() {
    // Reproduces the arrow-key half of the real-world bug: after multi-character
    // typing, arrow keys should still move the caret visibly. Without the
    // overlay-dirty fix, caret_offsets would stop tracking the actual text and
    // arrow keys would keep the cursor pinned to the position from the first
    // typed character.
    let (handle, tx) = test_runtime_and_channel();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    let value_for_modal = value.clone();
                    Box::new(Empty.with_modal(true, move || {
                        VStack::new((TextField::new(value_for_modal.clone()).placeholder("Email"),))
                            .padding(14.0)
                            .frame_width(360.0)
                            .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    }))
                })
            }))
        }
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
        x: overlay_bounds.origin.x + 30.0,
        y: overlay_bounds.origin.y + 25.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    // Type "abc"
    for ch in ["a", "b", "c"] {
        container.handle_input(keyboard_text_event(ch));
        container.rebuild();
        container.layout();
    }

    let cursor_at_end = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("focused field should render a caret after typing 'abc'");

    // Arrow-left should retreat the caret one grapheme to the left
    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::ArrowLeft),
        PhysicalKey::Code(PhysicalKeyCode::ArrowLeft),
        Modifiers::empty(),
    ));
    let cursor_after_left = cursor_rects(container.render())
        .into_iter()
        .next()
        .expect("arrow-left should keep the caret visible");

    assert!(
        cursor_after_left.origin.x < cursor_at_end.origin.x,
        "arrow-left should move caret left (at_end={}, after_left={})",
        cursor_at_end.origin.x,
        cursor_after_left.origin.x
    );
}

use crate::app::{ClipboardService, MemoryClipboardService};

/// Captured value binding shared between the test view factory and assertions.
type SharedValueBinding = Arc<parking_lot::Mutex<Option<Binding<String>>>>;

fn focus_modal_field(
    value: &str,
) -> (ViewContainer, SharedValueBinding, Arc<dyn ClipboardService>) {
    focus_modal_field_with(value, |f| f)
}

fn focus_modal_field_inner(
    value: &str,
    secure: bool,
) -> (ViewContainer, SharedValueBinding, Arc<dyn ClipboardService>) {
    focus_modal_field_with(value, move |f| f.secure(secure))
}

fn focus_modal_field_with(
    value: &str,
    customize: impl Fn(TextField) -> TextField + Send + Sync + 'static,
) -> (ViewContainer, SharedValueBinding, Arc<dyn ClipboardService>) {
    let (handle, tx) = test_runtime_and_channel();
    let binding: SharedValueBinding = Arc::new(parking_lot::Mutex::new(None));
    let initial = value.to_string();
    let customize = Arc::new(customize);
    let view_factory: ViewFactory = Box::new({
        let binding = binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let v = ctx.state(0, || initial.clone());
                    *binding.lock() = Some(v.clone());
                    let customize = customize.clone();
                    Box::new(Empty.with_modal(true, move || customize(TextField::new(v.clone()))))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let clipboard = MemoryClipboardService::shared();
    container.set_clipboard(Arc::clone(&clipboard));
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
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    (container, binding, clipboard)
}

fn press_primary(container: &mut ViewContainer, ch: char, code: PhysicalKeyCode) {
    container.handle_input(keyboard_key_event(
        Key::Character(ch),
        PhysicalKey::Code(code),
        Modifiers::primary_shortcut(),
    ));
}

fn field_value(binding: &SharedValueBinding) -> String {
    binding
        .lock()
        .as_ref()
        .expect("binding captured")
        .unwrap_get()
}

#[test]
fn cmd_c_copies_selection_to_clipboard() {
    let (mut container, _binding, clipboard) = focus_modal_field("abcd");
    press_primary(&mut container, 'a', PhysicalKeyCode::KeyA); // select all
    press_primary(&mut container, 'c', PhysicalKeyCode::KeyC); // copy
    assert_eq!(clipboard.read_text().unwrap(), "abcd");
}

#[test]
fn cmd_x_cuts_selection_to_clipboard() {
    let (mut container, binding, clipboard) = focus_modal_field("abcd");
    press_primary(&mut container, 'a', PhysicalKeyCode::KeyA);
    press_primary(&mut container, 'x', PhysicalKeyCode::KeyX);
    assert!(
        container.needs_layout(),
        "cut must request layout invalidation"
    );
    container.rebuild();
    container.layout();
    assert_eq!(clipboard.read_text().unwrap(), "abcd");
    assert_eq!(field_value(&binding), "");
}

#[test]
fn cmd_v_pastes_clipboard_text() {
    let (mut container, binding, clipboard) = focus_modal_field("");
    clipboard.write_text("xy").unwrap();
    press_primary(&mut container, 'v', PhysicalKeyCode::KeyV);
    assert!(
        container.needs_layout(),
        "paste must request layout invalidation"
    );
    container.rebuild();
    container.layout();
    assert_eq!(field_value(&binding), "xy");
}

#[test]
fn cmd_v_flattens_pasted_newlines() {
    let (mut container, binding, clipboard) = focus_modal_field("");
    clipboard.write_text("a\nb").unwrap();
    press_primary(&mut container, 'v', PhysicalKeyCode::KeyV);
    container.rebuild();
    container.layout();
    assert_eq!(field_value(&binding), "a b");
}

#[test]
fn secure_field_suppresses_copy_but_allows_paste() {
    let (mut container, binding, clipboard) = focus_modal_field_inner("secret", true);
    press_primary(&mut container, 'a', PhysicalKeyCode::KeyA);
    press_primary(&mut container, 'c', PhysicalKeyCode::KeyC);
    assert!(
        matches!(
            clipboard.read_text(),
            Err(crate::app::ClipboardError::Empty)
        ),
        "secure field must not copy its value to the clipboard"
    );

    clipboard.write_text("pw").unwrap();
    // caret is at end-of-selection; paste replaces selection
    press_primary(&mut container, 'v', PhysicalKeyCode::KeyV);
    container.rebuild();
    container.layout();
    assert_eq!(field_value(&binding), "pw");
}

#[test]
fn dispatch_command_copies_focused_field_selection() {
    use crate::input::Command;
    let (mut container, _binding, clipboard) = focus_modal_field("abcd");
    press_primary(&mut container, 'a', PhysicalKeyCode::KeyA); // select all
    container.dispatch_command(Command::text_copy());
    assert_eq!(clipboard.read_text().unwrap(), "abcd");
}

#[test]
fn cmd_v_paste_rejected_as_a_unit_by_input_filter() {
    use crate::component::InputFilter;
    // Build a digits-only field with initial value "42"; put "12a" on the
    // clipboard, press Cmd/Ctrl+V, and verify the whole run is rejected.
    let (mut container, binding, clipboard) =
        focus_modal_field_with("42", |f| f.input_filter(InputFilter::Integer));
    clipboard.write_text("12a").unwrap();
    press_primary(&mut container, 'v', PhysicalKeyCode::KeyV);
    container.rebuild();
    container.layout();
    assert_eq!(
        field_value(&binding),
        "42",
        "digits-only filter must reject the entire pasted run when any character fails"
    );
    assert_eq!(
        clipboard.read_text().unwrap(),
        "12a",
        "clipboard content must be unchanged after a rejected paste"
    );
}

#[test]
fn dispatch_command_paste_applies_layout_invalidation() {
    use crate::input::Command;
    let (mut container, binding, clipboard) = focus_modal_field("");
    clipboard.write_text("zz").unwrap();
    container.dispatch_command(Command::text_paste());
    assert!(
        container.needs_layout(),
        "menu-sourced paste must apply the layout invalidation like the keyboard path"
    );
    container.rebuild();
    container.layout();
    assert_eq!(field_value(&binding), "zz");
}

#[test]
fn dispatch_command_after_clear_root_is_ignored_not_panicking() {
    use crate::input::Command;
    let (mut container, _binding, clipboard) = focus_modal_field("abcd");
    press_primary(&mut container, 'a', PhysicalKeyCode::KeyA);
    container.clear_root();
    container.dispatch_command(Command::text_copy());
    assert!(
        matches!(
            clipboard.read_text(),
            Err(crate::app::ClipboardError::Empty)
        ),
        "dispatch after clear_root must be a quiet no-op"
    );
}

#[test]
fn dispatch_command_copy_is_suppressed_on_secure_field() {
    use crate::input::Command;
    let (mut container, _binding, clipboard) = focus_modal_field_inner("secret", true);
    press_primary(&mut container, 'a', PhysicalKeyCode::KeyA); // select all
    container.dispatch_command(Command::text_copy());
    assert!(
        matches!(
            clipboard.read_text(),
            Err(crate::app::ClipboardError::Empty)
        ),
        "menu-sourced copy must not exfiltrate a secure field's value"
    );
}
