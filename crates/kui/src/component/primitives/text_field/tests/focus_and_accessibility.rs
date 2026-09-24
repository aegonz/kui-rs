//! Focus events, disabled handling, accessibility tests.

use super::support::*;

struct PanicTextFieldTheme;

impl KuiControlTheme for PanicTextFieldTheme {
    fn button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::default()
    }

    fn primary_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::primary()
    }

    fn destructive_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::destructive()
    }

    fn text_field(&self) -> TextFieldStyle {
        panic!("intentional text field theme panic")
    }

    fn menu_colors(&self) -> crate::composites::MenuColors {
        crate::composites::MenuColors::default()
    }

    fn tab_bar(&self) -> crate::component::data::TabBarStyle {
        crate::component::data::TabBarStyle::default()
    }

    fn switch(&self) -> crate::composites::SwitchStyle {
        crate::composites::SwitchStyle::default()
    }
}

#[test]
fn panicking_theme_does_not_publish_focus_owner_or_dependency_edges() {
    let value = test_binding("a");
    let focused = FocusState::new();
    let mut env = Environment::new();
    env.insert(Arc::new(PanicTextFieldTheme) as Arc<dyn KuiControlTheme>);
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        TextField::new(value.clone())
            .focus_state(focused.clone())
            .build(&mut ctx)
    }));

    assert!(result.is_err());
    assert_eq!(focused.bound_element_id(), None);
    assert_eq!(focused.subscriber_count(), 0);
    assert_eq!(value.dependency_edge_count(), 0);
    assert!(!harness.registry.has_dirty());
}

#[test]
fn value_and_focus_own_exact_rebuild_edges() {
    let value = test_binding("a");
    let focused = FocusState::new();
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = TextField::new(value.clone())
        .focus_state(focused.clone())
        .build(&mut ctx);
    assert_eq!(value.dependency_edge_count(), 1);
    assert_eq!(focused.subscriber_count(), 1);
    assert_eq!(focused.bound_element_id(), Some(element.id));
    assert!(
        !harness.registry.has_dirty(),
        "initial focus owner registration must not manufacture a frame",
    );

    harness.registry.clear();
    value.set("b".to_string());
    assert!(harness.registry.is_dirty(element.id));
    assert!(harness.registry.is_accessibility_changed(element.id));

    harness.registry.clear();
    focused.request_focus();
    assert!(harness.registry.is_dirty(element.id));
    assert!(harness.registry.is_accessibility_changed(element.id));
}

#[test]
fn focus_gained_selects_all_when_configured() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("abcd"))
        .select_all_on_focus(true)
        .build(&mut ctx);

    let result = element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Programmatic,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 160.0, 34.0),
    );

    assert_eq!(result, EventOutcome::redraw());
    assert_eq!(element.selection_range(), Some((0, 4)));
    assert_eq!(element.caret_index, 4);
}

#[test]
fn hit_test_margin_is_configurable_and_rebuilds() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let binding = test_binding("abcd");
    let mut element = TextField::new(binding.clone())
        .hit_test_margin(EdgeInsets::all(6.0))
        .build(&mut ctx);

    assert_eq!(Element::hit_test_margin(&element), EdgeInsets::all(6.0));

    let changed = TextField::new(binding)
        .hit_test_margin(EdgeInsets::all(2.0))
        .rebuild(&mut element, &mut ctx);

    assert!(changed);
    assert_eq!(Element::hit_test_margin(&element), EdgeInsets::all(2.0));
}

#[test]
fn unmodified_escape_runs_cancel_callback_before_escape_behavior() {
    let canceled = Arc::new(AtomicUsize::new(0));
    let canceled_clone = canceled.clone();
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .escape_behavior(TextFieldEscapeBehavior::Clear)
        .on_cancel(move || {
            canceled_clone.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &key_event(Key::Named(NamedKey::Escape), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::handled());
    assert_eq!(canceled.load(Ordering::SeqCst), 1);
    assert_eq!(binding.unwrap_get(), "abc");
}

#[test]
fn focus_lost_runs_blur_callback() {
    let blurred = Arc::new(AtomicUsize::new(0));
    let blurred_clone = blurred.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding(""))
        .on_blur(move || {
            blurred_clone.fetch_add(1, Ordering::SeqCst);
        })
        .build(&mut ctx);
    focus(&element);

    let result = element.on_event(
        &InputEvent::FocusLost {
            reason: FocusReason::Pointer,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::redraw());
    assert_eq!(blurred.load(Ordering::SeqCst), 1);
    assert!(!element.is_focused());
}

#[test]
fn focus_events_toggle_focused_state() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("")).build(&mut ctx);

    assert_eq!(
        element.on_event(
            &InputEvent::FocusGained {
                reason: FocusReason::Pointer,
                visible: false,
                timestamp: EventTimestamp::now()
            },
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
        ),
        EventOutcome::redraw()
    );
    assert!(element.is_focused());

    assert_eq!(
        element.on_event(
            &InputEvent::FocusLost {
                reason: FocusReason::Pointer,
                timestamp: EventTimestamp::now()
            },
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
        ),
        EventOutcome::redraw()
    );
    assert!(!element.is_focused());
}

#[test]
fn external_focus_state_reflects_focus_events() {
    let value = test_binding("");
    let focused = FocusState::new();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(value)
        .focus_state(focused.clone())
        .build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(focused.is_focused());

    element.on_event(
        &InputEvent::FocusLost {
            reason: FocusReason::Pointer,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!focused.is_focused());
}

#[test]
fn rebuild_can_replace_external_focus_state() {
    let value = test_binding("");
    let first_focused = FocusState::new();
    let second_focused = FocusState::new();
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let mut element = TextField::new(value.clone())
        .focus_state(first_focused.clone())
        .build(&mut ctx);
    let id = element.id;
    assert_eq!(first_focused.bound_element_id(), Some(id));
    harness.registry.clear();

    let changed = TextField::new(value)
        .focus_state(second_focused.clone())
        .rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert_eq!(first_focused.bound_element_id(), None);
    assert_eq!(second_focused.bound_element_id(), Some(id));
    assert_eq!(first_focused.subscriber_count(), 0);
    assert_eq!(second_focused.subscriber_count(), 1);
    assert!(
        !harness.registry.has_dirty(),
        "focus source replacement metadata must not enqueue another frame",
    );

    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );
    assert!(!first_focused.is_focused());
    assert!(second_focused.is_focused());
}

#[test]
fn unmount_clears_only_the_field_owned_focus_metadata() {
    let value = test_binding("");
    let focused = FocusState::new();
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let mut element = TextField::new(value)
        .focus_state(focused.clone())
        .build(&mut ctx);
    let id = element.id;
    assert_eq!(focused.bound_element_id(), Some(id));

    let runtime =
        crate::lifecycle::RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle());
    crate::reconciler::Reconciler::unmount_tree(&mut element, &runtime);

    assert_eq!(focused.bound_element_id(), None);
    assert_eq!(focused.subscriber_count(), 0);
}

#[test]
fn stale_field_unmount_does_not_clear_a_newer_shared_focus_owner() {
    let focused = FocusState::new();
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let mut first = TextField::new(test_binding("first"))
        .focus_state(focused.clone())
        .build(&mut ctx);
    let mut second = TextField::new(test_binding("second"))
        .focus_state(focused.clone())
        .build(&mut ctx);
    assert_eq!(focused.bound_element_id(), Some(second.id));
    assert_eq!(focused.subscriber_count(), 2);

    let runtime =
        crate::lifecycle::RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle());
    crate::reconciler::Reconciler::unmount_tree(&mut first, &runtime);
    assert_eq!(focused.bound_element_id(), Some(second.id));
    assert_eq!(focused.subscriber_count(), 1);

    crate::reconciler::Reconciler::unmount_tree(&mut second, &runtime);
    assert_eq!(focused.bound_element_id(), None);
    assert_eq!(focused.subscriber_count(), 0);
}

#[test]
fn focus_state_request_focus_marks_pending_focus_request() {
    let value = test_binding("");
    let focused = FocusState::new();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(value.clone())
        .focus_state(focused.clone())
        .build(&mut ctx);

    assert_eq!(Focusable::pending_focus_request(&element), None);

    focused.request_focus();
    let _ = TextField::new(value)
        .focus_state(focused.clone())
        .rebuild(&mut element, &mut ctx);

    assert_eq!(
        Focusable::pending_focus_request(&element),
        Some(crate::state::FocusRequest::Focus)
    );

    // The host drains via the atomic take (audit B9): the taken value is
    // the one applied, and the pending slot empties in the same step.
    assert_eq!(
        Focusable::take_pending_focus_request(&mut element),
        Some(crate::state::FocusRequest::Focus)
    );
    assert_eq!(Focusable::pending_focus_request(&element), None);
}

#[test]
fn disabled_field_still_processes_focus_and_capture_cleanup() {
    let binding = test_binding("abcd");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 160.0, 34.0);

    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    element.on_event(
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    element.on_event(
        &ime_composition("x", Some((1, 1))),
        &EventContext::test_default(),
        bounds,
    );
    element.select_all();
    assert!(element.is_focused());
    assert!(element.is_hovered());
    assert_eq!(element.selection_range(), Some((0, 4)));
    assert_eq!(element.ime_preedit, "x");

    assert!(
        TextField::new(binding)
            .disabled(true)
            .rebuild(&mut element, &mut ctx)
    );

    assert_eq!(
        element.on_event(
            &InputEvent::MouseLeft {
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        ),
        EventOutcome::redraw()
    );
    assert!(!element.is_hovered());

    assert_eq!(
        element.on_event(
            &InputEvent::PointerCaptureLost {
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        ),
        EventOutcome::redraw()
    );

    assert_eq!(
        element.on_event(
            &InputEvent::FocusLost {
                reason: FocusReason::Removed,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        ),
        EventOutcome::redraw()
    );
    assert!(!element.is_focused());
    assert_eq!(element.selection_range(), None);
    assert!(element.ime_preedit.is_empty());
}

#[test]
fn accessibility_reports_selected_state() {
    let binding = test_binding("abc");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(binding).build(&mut build_ctx);
    focus(&element);

    let size = element.layout(
        BoxConstraints::tight(Size::new(160.0, 34.0)),
        &mut layout_ctx,
    );
    element.on_event(
        &key_event_with_modifiers(Key::Character('a'), None, primary_shortcut_modifiers()),
        &EventContext::test_default(),
        Rect::new(Point::ZERO, size),
    );

    let node = element.accessibility().expect("text field is accessible");
    assert!(node.state.selected);
}

#[test]
fn disabled_field_ignores_events_and_uses_disabled_cursor() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .disabled(true)
        .build(&mut ctx);

    let result = element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.unwrap_get(), "");
    assert_eq!(element.cursor_style(), Some(CursorStyle::NotAllowed));
}

#[test]
fn restore_focus_when_enabled_policy_is_opt_in_and_rebuildable() {
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone())
        .disabled(true)
        .build(&mut ctx);

    assert_eq!(
        Focusable::focus_restore_policy(&element),
        FocusRestorePolicy::Clear
    );

    assert!(
        TextField::new(binding.clone())
            .disabled(true)
            .restore_focus_when_enabled(true)
            .rebuild(&mut element, &mut ctx)
    );
    assert_eq!(
        Focusable::focus_restore_policy(&element),
        FocusRestorePolicy::RestoreWhenFocusable
    );

    assert!(
        TextField::new(binding)
            .disabled(true)
            .restore_focus_when_enabled(false)
            .rebuild(&mut element, &mut ctx)
    );
    assert_eq!(
        Focusable::focus_restore_policy(&element),
        FocusRestorePolicy::Clear
    );
}
