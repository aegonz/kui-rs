//! Focus lifecycle: window blur, disable/restore, sibling fallback, keyboard navigation.

use super::*;

#[test]
fn test_window_blur_preserves_element_focus_but_gates_keyboard() {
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
                    Box::new(TextField::new(value).placeholder("Name"))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 80.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(
        container.interaction_state().focused().is_some(),
        "clicked text field should become focused on press"
    );
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(container.interaction_state().captured().is_none());
    assert!(container.interaction_state().focused().is_some());

    container.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    assert!(container.interaction_state().focused().is_some());

    container.handle_input(keyboard_text_event("x"));
    let value = value_binding
        .lock()
        .as_ref()
        .expect("binding should be captured")
        .unwrap_get();
    assert_eq!(value, "");
}

#[test]
fn focused_text_field_disabling_clears_caret_and_can_refocus_after_reenable() {
    let (handle, tx) = test_runtime_and_channel();
    let disabled = Observable::new(false);
    let disabled_for_view = disabled.clone();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let disabled = ctx.read(&disabled_for_view);
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    Box::new(VStack::new((TextField::new(value)
                        .placeholder("Password")
                        .secure(true)
                        .disabled(disabled)
                        .frame_size(160.0, 34.0),)))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 100.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(container.interaction_state().captured().is_none());
    assert!(container.interaction_state().focused().is_some());
    assert!(
        !cursor_rects(container.render()).is_empty(),
        "focused empty secure field should render a caret"
    );

    disabled.set(true);
    container.rebuild();
    container.layout();

    assert!(container.interaction_state().focused().is_none());
    assert!(container.focus_manager().focused().is_none());
    assert!(
        cursor_rects(container.render()).is_empty(),
        "disabled field must not keep a stale focused caret"
    );

    container.handle_input(keyboard_text_event("x"));
    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "",
        "disabled field should not receive keyboard input"
    );

    disabled.set(false);
    container.rebuild();
    container.layout();
    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(
        container.interaction_state().focused().is_some(),
        "re-enabled field should become focused again on press"
    );
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.interaction_state().focused().is_some(),
        "re-enabled field should become focused again on click"
    );
    container.handle_input(keyboard_text_event("x"));

    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "x",
        "re-enabled field should regain focus and accept typing after click"
    );
}

#[test]
fn focused_text_field_can_restore_focus_after_temporary_disable_when_opted_in() {
    let (handle, tx) = test_runtime_and_channel();
    let disabled = Observable::new(false);
    let disabled_for_view = disabled.clone();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let disabled = ctx.read(&disabled_for_view);
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    Box::new(VStack::new((TextField::new(value)
                        .placeholder("Password")
                        .secure(true)
                        .disabled(disabled)
                        .restore_focus_when_enabled(true)
                        .frame_size(160.0, 34.0),)))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 100.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(container.interaction_state().focused().is_some());

    disabled.set(true);
    container.rebuild();
    container.layout();

    assert!(container.interaction_state().focused().is_none());
    assert!(
        cursor_rects(container.render()).is_empty(),
        "disabled field must not render a focused caret while waiting to restore"
    );
    container.handle_input(keyboard_text_event("x"));
    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "",
        "disabled field should not receive keyboard input while focus is cleared"
    );
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.interaction_state().focused().is_none(),
        "clicking the same disabled field should not keep focus alive while busy"
    );

    disabled.set(false);
    container.rebuild();
    container.layout();

    assert!(
        container.interaction_state().focused().is_some(),
        "opted-in field should restore focus when it becomes focusable again"
    );
    assert!(
        !cursor_rects(container.render()).is_empty(),
        "restored field should render a caret again"
    );
    container.handle_input(keyboard_text_event("x"));
    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "x",
        "restored field should accept keyboard input without a second click"
    );
}

#[test]
fn pending_focus_restore_is_cancelled_when_user_focuses_another_field() {
    let (handle, tx) = test_runtime_and_channel();
    let disabled = Observable::new(false);
    let disabled_for_view = disabled.clone();
    let first_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let second_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let first_binding = first_binding.clone();
        let second_binding = second_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let disabled = ctx.read(&disabled_for_view);
                    let first = ctx.state(0, String::new);
                    let second = ctx.state(1, String::new);
                    *first_binding.lock() = Some(first.clone());
                    *second_binding.lock() = Some(second.clone());
                    Box::new(
                        VStack::new((
                            TextField::new(first)
                                .placeholder("Password")
                                .disabled(disabled)
                                .restore_focus_when_enabled(true)
                                .frame_size(160.0, 34.0),
                            TextField::new(second)
                                .placeholder("Other")
                                .frame_size(160.0, 34.0),
                        ))
                        .spacing(4.0),
                    )
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 120.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    disabled.set(true);
    container.rebuild();
    container.layout();
    assert!(container.interaction_state().focused().is_none());

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 48.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 48.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(container.interaction_state().focused().is_some());

    disabled.set(false);
    container.rebuild();
    container.layout();
    container.handle_input(keyboard_text_event("z"));

    assert_eq!(
        first_binding
            .lock()
            .as_ref()
            .expect("first binding should be captured")
            .unwrap_get(),
        "",
        "cancelled restore should not send text back to the first field"
    );
    assert_eq!(
        second_binding
            .lock()
            .as_ref()
            .expect("second binding should be captured")
            .unwrap_get(),
        "z",
        "the user-selected field should keep keyboard focus"
    );
}

#[test]
fn pending_focus_restore_is_cancelled_when_user_clicks_elsewhere() {
    let (handle, tx) = test_runtime_and_channel();
    let disabled = Observable::new(false);
    let disabled_for_view = disabled.clone();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let disabled = ctx.read(&disabled_for_view);
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    Box::new(VStack::new((TextField::new(value)
                        .placeholder("Password")
                        .disabled(disabled)
                        .restore_focus_when_enabled(true)
                        .frame_size(160.0, 34.0),)))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 100.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 10.0, 10.0);
    assert!(container.interaction_state().focused().is_some());

    disabled.set(true);
    container.rebuild();
    container.layout();
    assert!(container.interaction_state().focused().is_none());

    click_left(&mut container, 220.0, 90.0);

    disabled.set(false);
    container.rebuild();
    container.layout();
    assert!(
        container.interaction_state().focused().is_none(),
        "clicking anywhere else should cancel focus restoration"
    );
    container.handle_input(keyboard_text_event("x"));
    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "",
        "cancelled restore should not send text back to the re-enabled field"
    );
}

#[test]
fn pending_focus_restore_is_cancelled_by_keyboard_focus_navigation() {
    let (handle, tx) = test_runtime_and_channel();
    let disabled = Observable::new(false);
    let disabled_for_view = disabled.clone();
    let first_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let second_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let first_binding = first_binding.clone();
        let second_binding = second_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let disabled = ctx.read(&disabled_for_view);
                    let first = ctx.state(0, String::new);
                    let second = ctx.state(1, String::new);
                    *first_binding.lock() = Some(first.clone());
                    *second_binding.lock() = Some(second.clone());
                    Box::new(
                        VStack::new((
                            TextField::new(first)
                                .placeholder("Password")
                                .disabled(disabled)
                                .restore_focus_when_enabled(true)
                                .frame_size(160.0, 34.0),
                            TextField::new(second)
                                .placeholder("Other")
                                .frame_size(160.0, 34.0),
                        ))
                        .spacing(4.0),
                    )
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 120.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 10.0, 10.0);
    assert!(container.interaction_state().focused().is_some());

    disabled.set(true);
    container.rebuild();
    container.layout();
    assert!(container.interaction_state().focused().is_none());

    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    ));
    assert!(
        container.interaction_state().focused().is_some(),
        "Tab should move focus to the next available field while the first is disabled"
    );

    disabled.set(false);
    container.rebuild();
    container.layout();
    container.handle_input(keyboard_text_event("z"));

    assert_eq!(
        first_binding
            .lock()
            .as_ref()
            .expect("first binding should be captured")
            .unwrap_get(),
        "",
        "keyboard navigation should cancel restore to the first field"
    );
    assert_eq!(
        second_binding
            .lock()
            .as_ref()
            .expect("second binding should be captured")
            .unwrap_get(),
        "z",
        "the keyboard-selected field should keep focus"
    );
}

#[test]
fn focus_restoration_picks_sibling_after_focused_unmount() {
    // Two sibling buttons in a SceneSwitch: focus the first, then swap
    // the scene so the focused button is gone. Restoration should land
    // on whatever focusable survives at a comparable path.
    let (handle, tx) = test_runtime_and_channel();
    let scene = Observable::new(TestScene::Login);
    let scene_for_view = scene.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let current = ctx.read(&scene_for_view);
                let id = match current {
                    TestScene::Login => "login",
                    TestScene::Workspace => "workspace",
                };
                Box::new(SceneSwitch::new(id, |scene| match scene {
                    scene if scene.as_str() == "login" => {
                        Box::new(Button::text("Login")) as Box<dyn AnyView>
                    }
                    _ => Box::new(Button::text("Workspace")) as Box<dyn AnyView>,
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(160.0, 80.0));
    container.rebuild();
    container.layout();

    // Click into the Login button to grab focus.
    click_left(&mut container, 12.0, 12.0);
    let initial = container
        .focus_manager()
        .focused()
        .map(|f| f.element_id)
        .expect("login button focused after click");

    // Swap scenes — the Login button is unmounted; restoration should
    // pick the Workspace button (the one surviving focusable).
    scene.set(TestScene::Workspace);
    container.rebuild();
    container.layout();

    let restored = container
        .focus_manager()
        .focused()
        .map(|f| f.element_id)
        .expect("restoration installs the surviving focusable");
    assert_ne!(restored, initial);
}

/// Restoration must stay near where focus was, not jump to document start.
///
/// With no same-parent sibling surviving, the fallback picked the first
/// focusable in whole-tree *document* order — which in a real app is whatever
/// happens to be top-left (in client-app, the top bar). Focus teleporting
/// across the document on tree churn is invisible, unlogged, and triggered by
/// no user action. Walk the removed element's ancestor chain outward instead,
/// so the nearest surviving focusable wins.
#[test]
fn focus_restoration_prefers_the_nearest_ancestor_subtree() {
    let (handle, tx) = test_runtime_and_channel();
    let show_deep = Observable::new(true);
    let show_for_view = show_deep.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let deep_visible = ctx.read(&show_for_view);
                // far  = the document-order-first focusable (the wrong answer)
                // deep = focused, then removed
                // near = deep's nearest surviving focusable, one level up
                let deep = DynView::new(if deep_visible {
                    Box::new(Button::text("deep")) as Box<dyn AnyView>
                } else {
                    Box::new(crate::component::primitives::TextView::new("gone"))
                });
                Box::new(VStack::new((
                    Button::text("far"),
                    VStack::new((VStack::new((deep,)), Button::text("near"))),
                )))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 300.0));
    container.rebuild();
    container.layout();

    let tab = |container: &mut ViewContainer| {
        container.handle_input(keyboard_key_event(
            Key::Named(NamedKey::Tab),
            PhysicalKey::Unidentified,
            Modifiers::empty(),
        ));
        container
            .focus_manager()
            .focused()
            .map(|f| f.path.clone())
            .expect("tab must focus something")
    };
    let far_path = tab(&mut container);
    let deep_path = tab(&mut container);
    assert_ne!(far_path, deep_path, "fixture must expose two focusables");

    show_deep.set(false);
    container.rebuild();
    container.layout();

    let restored_path = container
        .focus_manager()
        .focused()
        .map(|f| f.path.clone())
        .expect("restoration must install a surviving focusable");

    // Proximity, expressed without hardcoding wrapper depth: the restored
    // target must share a longer path prefix with the removed element than
    // the document-order-first focusable does.
    let shared = |a: &[usize], b: &[usize]| a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let near_score = shared(&restored_path, &deep_path);
    let far_score = shared(&far_path, &deep_path);
    assert!(
        near_score > far_score,
        "restoration must prefer the nearest surviving ancestor subtree: \
         restored {restored_path:?} shares {near_score} with removed {deep_path:?}, \
         but document-order-first {far_path:?} shares {far_score}"
    );
}

#[test]
fn focus_restoration_clears_when_no_focusables_remain() {
    let (handle, tx) = test_runtime_and_channel();
    let show_button = Observable::new(true);
    let show_for_view = show_button.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let visible = ctx.read(&show_for_view);
                if visible {
                    Box::new(Button::text("Only")) as Box<dyn AnyView>
                } else {
                    Box::new(crate::component::primitives::TextView::new("idle"))
                        as Box<dyn AnyView>
                }
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(160.0, 80.0));
    container.rebuild();
    container.layout();

    click_left(&mut container, 12.0, 12.0);
    assert!(container.focus_manager().focused().is_some());

    show_button.set(false);
    container.rebuild();
    container.layout();

    // No focusables survive — restoration policy must clear focus.
    assert!(container.focus_manager().focused().is_none());
}

/// Tab must not be swallowed when traversal has nothing to do.
///
/// `handle_tab_traversal` returned "handled" even when the tab order was empty
/// or there was no next target, so Tab never reached the focused element or any
/// fallback. That forecloses every legitimate consumer of Tab — a rich-text or
/// code editor that indents — and makes an inert keypress indistinguishable
/// from a handled one.
#[test]
fn tab_falls_through_when_there_is_nothing_to_traverse() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        // No focusables anywhere: the tab order is empty.
        Box::new(crate::component::primitives::TextView::new("inert"))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(160.0, 80.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.focus_manager().focused().is_none());

    let handled = container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    ));

    assert!(
        !handled,
        "Tab with an empty tab order moved no focus, so it must fall through \
         rather than report itself handled"
    );
}

#[test]
fn clicking_non_focusable_element_preserves_focus() {
    // Industry-aligned contract (DOM, AppKit, SwiftUI, Flutter):
    // pressing a non-focusable element does NOT clear focus from
    // whatever is currently focused. Focus only moves when a
    // focusable element is hit.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(VStack::new((TextField::new(value)
                    .placeholder("Name")
                    .frame_size(160.0, 34.0),)))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 200.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 20.0, 12.0);
    let focused_before = container
        .interaction_state()
        .focused()
        .expect("text field focused after click");

    // (20, 150) is inside the VStack but well below the 34-tall
    // TextField — a non-focusable region of the layout.
    click_left(&mut container, 20.0, 150.0);

    let focused_after = container
        .interaction_state()
        .focused()
        .expect("focus is preserved after press on non-focusable region");
    assert_eq!(
        focused_before, focused_after,
        "focus should not move when the press hits a non-focusable element"
    );
}

#[test]
fn clicking_outside_all_elements_preserves_focus() {
    // A press that misses every hit-testable element does not clear
    // focus either. The "click hits nothing" pipeline used to call
    // clear_main_focus; it no longer does.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value)
                        .placeholder("Name")
                        .frame_size(160.0, 34.0),
                )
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
    click_left(&mut container, 20.0, 12.0);
    let focused_before = container
        .interaction_state()
        .focused()
        .expect("text field focused after click");

    // Click at a point that lies outside every hit-test target. The
    // text field is anchored at the top-left; (700, 500) is far away
    // in the empty container background.
    click_left(&mut container, 700.0, 500.0);

    let focused_after = container
        .interaction_state()
        .focused()
        .expect("focus is preserved after press that misses all targets");
    assert_eq!(
        focused_before, focused_after,
        "focus should not move when a press hits nothing"
    );
}
