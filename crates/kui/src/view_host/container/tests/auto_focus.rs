//! Auto-focus behavior on conditional appearance and mounted text fields.

use super::*;

#[test]
fn auto_focus_focuses_first_descendant_after_conditional_branch_appears() {
    let (handle, tx) = test_runtime_and_channel();
    let show = Observable::new(false);
    let show_for_view = show.clone();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    if ctx.read(&show_for_view) {
                        let value = ctx.state(0, String::new);
                        *value_binding.lock() = Some(value.clone());
                        Box::new(
                            TextField::new(value)
                                .frame_size(160.0, 34.0)
                                .auto_focus(true),
                        ) as Box<dyn AnyView>
                    } else {
                        Box::new(Empty) as Box<dyn AnyView>
                    }
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 100.0));
    container.rebuild();
    container.layout();
    assert!(container.interaction_state().focused().is_none());

    show.set(true);
    container.rebuild();
    container.layout();

    assert!(container.interaction_state().focused().is_some());
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(keyboard_text_event("x"));

    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "x"
    );
}

#[test]
fn auto_focus_applies_a_runtime_enabled_flip_on_a_stable_child_subtree() {
    // Regression (#1a): `.auto_focus(enabled)` is documented to fire when
    // `enabled` flips false→true. Before the fix, `AutoFocusElement` carried
    // dirty tracking and so participated in the reconciler's clean-subtree
    // dirty-skip: a prop-flip delivered by a rebuilding PARENT to an otherwise
    // clean auto_focus CHILD was dropped (the child was skipped before its
    // rebuild ran), so auto_focus only honored mount-time / conditional
    // appearance. Dropping the element's dirty tracking lets the parent's
    // prop-flip reconcile and the focus apply.
    let (handle, tx) = test_runtime_and_channel();
    let enable = Observable::new(false);
    let enable_for_view = enable.clone();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    // The narrow scope owns `enable` and regenerates the VStack.
                    // The TextField has no dependency of its own, so it is otherwise
                    // clean during that scope rebuild — exactly the dirty-skip case.
                    let on = ctx.read(&enable_for_view);
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    Box::new(VStack::new((TextField::new(value)
                        .frame_size(160.0, 34.0)
                        .auto_focus(on),))) as Box<dyn AnyView>
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 100.0));
    container.rebuild();
    container.layout();
    assert!(
        container.interaction_state().focused().is_none(),
        "nothing should be focused while auto_focus(enabled=false)"
    );

    // Runtime prop-flip false→true on the already-mounted child subtree.
    enable.set(true);
    container.rebuild();
    container.layout();

    assert!(
        container.interaction_state().focused().is_some(),
        "a runtime enabled false→true flip on a stable child subtree must focus it"
    );
}

#[test]
fn auto_focus_is_one_shot_after_user_focuses_another_field() {
    let (handle, tx) = test_runtime_and_channel();
    let revision = Observable::new(0usize);
    let revision_for_view = revision.clone();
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
                    let _revision = ctx.read(&revision_for_view);
                    let first = ctx.state(0, String::new);
                    let second = ctx.state(1, String::new);
                    *first_binding.lock() = Some(first.clone());
                    *second_binding.lock() = Some(second.clone());
                    Box::new(
                        VStack::new((
                            TextField::new(first)
                                .frame_size(160.0, 34.0)
                                .auto_focus(true),
                            TextField::new(second).frame_size(160.0, 34.0),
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
    assert!(container.interaction_state().focused().is_some());
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    click_left(&mut container, 10.0, 48.0);
    container.handle_input(keyboard_text_event("b"));
    revision.set(1);
    container.rebuild();
    container.layout();
    container.handle_input(keyboard_text_event("c"));

    assert_eq!(
        first_binding
            .lock()
            .as_ref()
            .expect("first binding should be captured")
            .unwrap_get(),
        ""
    );
    assert_eq!(
        second_binding
            .lock()
            .as_ref()
            .expect("second binding should be captured")
            .unwrap_get(),
        "bc"
    );
}

#[test]
fn mounted_text_field_selects_all_on_auto_focus() {
    let (handle, tx) = test_runtime_and_channel();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || "abcd".to_string());
                    *value_binding.lock() = Some(value.clone());
                    Box::new(
                        TextField::new(value)
                            .select_all_on_focus(true)
                            .frame_size(160.0, 34.0)
                            .auto_focus(true),
                    )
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
    container.handle_input(keyboard_text_event("x"));

    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "x"
    );
}

#[test]
fn mounted_text_field_escape_runs_cancel_callback() {
    let (handle, tx) = test_runtime_and_channel();
    let canceled = Arc::new(AtomicUsize::new(0));
    let canceled_for_view = canceled.clone();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_binding = value_binding.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || "abc".to_string());
                    let canceled = canceled_for_view.clone();
                    *value_binding.lock() = Some(value.clone());
                    Box::new(
                        TextField::new(value)
                            .escape_behavior(crate::TextFieldEscapeBehavior::Clear)
                            .on_cancel(move || {
                                canceled.fetch_add(1, Ordering::SeqCst);
                            })
                            .frame_size(160.0, 34.0)
                            .auto_focus(true),
                    )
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
    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Escape),
        PhysicalKey::Code(PhysicalKeyCode::Escape),
        Modifiers::empty(),
    ));

    assert_eq!(canceled.load(Ordering::SeqCst), 1);
    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "abc"
    );
}

#[test]
fn mounted_text_field_blur_runs_callback() {
    let (handle, tx) = test_runtime_and_channel();
    let blurred = Arc::new(AtomicUsize::new(0));
    let blurred_for_view = blurred.clone();

    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let first = ctx.state(0, String::new);
                let second = ctx.state(1, String::new);
                let blurred = blurred_for_view.clone();
                Box::new(
                    VStack::new((
                        TextField::new(first)
                            .on_blur(move || {
                                blurred.fetch_add(1, Ordering::SeqCst);
                            })
                            .frame_size(160.0, 34.0)
                            .auto_focus(true),
                        TextField::new(second).frame_size(160.0, 34.0),
                    ))
                    .spacing(4.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 120.0));
    container.rebuild();
    container.layout();

    click_left(&mut container, 10.0, 48.0);

    assert_eq!(blurred.load(Ordering::SeqCst), 1);
}
