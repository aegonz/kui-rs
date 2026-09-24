use super::*;
use crate::accessibility::AccessibilityRole;
use crate::component::AnyElement;
use crate::component::{EventTimestamp, FocusReason};
use crate::environment::Environment;
use crate::gesture::Gesture;
use crate::input::{Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey};
use crate::interaction::FocusBehavior;
use crate::layout::Point as LayoutPoint;
use crate::render::Primitive;
use crate::state::Binding;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

fn test_binding(initial: bool) -> Binding<bool> {
    let h = crate::test_redraw::test_redraw_harness();
    let id = ElementId::new();
    let (signal, _) = crate::state::get_or_init_state(
        &h.storage,
        id,
        crate::state::StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Never,
        || initial,
    );
    Binding::new(signal, h.state_ref)
}

fn build_element(checkbox: Checkbox) -> CheckboxElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    checkbox.build(&mut ctx)
}

#[test]
fn external_binding_write_uses_exact_paint_and_accessibility_edge() {
    let checked = test_binding(false);
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = Checkbox::new(checked.clone()).build(&mut ctx);
    assert_eq!(checked.dependency_edge_count(), 1);
    harness.registry.clear();

    checked.set(true);

    assert!(harness.registry.is_paint_only(element.id));
    assert!(!harness.registry.is_dirty(element.id));
    assert!(harness.registry.is_accessibility_changed(element.id));
}

/// One-element resolver for [`SessionCtx::holder_mut`].
struct LocalCheckboxResolver<'a> {
    element: &'a mut CheckboxElement,
    bounds: Rect,
}

impl crate::interaction::HolderResolver for LocalCheckboxResolver<'_> {
    fn resolve_holder(&mut self, _id: ElementId) -> Option<crate::interaction::HolderRef<'_>> {
        Some(crate::interaction::HolderRef {
            element: self.element as &mut dyn std::any::Any,
            bounds: self.bounds,
        })
    }
}

struct TestCheckboxPress {
    session: crate::interaction::PointerSession,
}

impl TestCheckboxPress {
    fn begin(
        element: &mut CheckboxElement,
        event: &InputEvent,
        bounds: Rect,
    ) -> (EventOutcome, Self) {
        let id = Element::element_id(element);
        let mut requests = crate::interaction::SessionRequestTestHarness::election();
        let event_ctx = requests.context(crate::component::EventPhase::Target, id, Some(id));
        let outcome = crate::component::AnyElement::on_event(element, event, &event_ctx, bounds);
        let mut sessions = requests.drain();
        assert_eq!(sessions.len(), 1, "press must submit exactly one session");
        let session = sessions.pop().expect("checked one session");
        (outcome, Self { session })
    }

    fn end(
        mut self,
        element: &mut CheckboxElement,
        bounds: Rect,
        cursor: LayoutPoint,
        reason: crate::interaction::SessionEndReason,
    ) {
        let holder = self.session.holder;
        let mut resolver = LocalCheckboxResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(cursor, holder).with_resolver(&mut resolver);
        self.session.handler.on_end(&mut ctx, reason);
    }
}

fn render_at(element: &CheckboxElement, size: Size) -> Vec<Primitive> {
    let mut render_ctx = RenderContext::new();
    Element::render(element, &mut render_ctx, size);
    render_ctx.into_primitives()
}

fn focus(element: &mut CheckboxElement, bounds: Rect, visible: bool) {
    crate::component::AnyElement::on_event(
        element,
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
}

fn space_key_event() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Space),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

fn enter_key_event() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Enter),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

fn mouse_press(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn mouse_release(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn checkbox_default_style_matches_14_by_14() {
    let style = CheckboxStyle::default();
    assert_eq!(style.size, Size::new(14.0, 14.0));
    assert!((style.corner_radius - 3.0).abs() < f32::EPSILON);
    assert!(!style.shadow_focused.is_empty());
}

#[test]
fn checkbox_layout_returns_style_size() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = build_element(Checkbox::new(test_binding(false)));
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    assert_eq!(size, Size::new(14.0, 14.0));
}

#[test]
fn checkbox_cursor_reflects_enabled_state() {
    let enabled = build_element(Checkbox::new(test_binding(false)));
    assert_eq!(Element::cursor_style(&enabled), Some(CursorStyle::Pointer));

    let disabled = build_element(Checkbox::new(test_binding(false)).disabled(true));
    assert_eq!(
        Element::cursor_style(&disabled),
        Some(CursorStyle::NotAllowed)
    );
}

#[test]
fn checkbox_layout_uses_custom_size() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = build_element(Checkbox::new(test_binding(false)).style(CheckboxStyle {
        size: Size::new(20.0, 20.0),
        ..CheckboxStyle::default()
    }));
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    assert_eq!(size, Size::new(20.0, 20.0));
}

#[test]
fn checkbox_toggles_on_left_release_inside_bounds() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);

    let (press, session) = TestCheckboxPress::begin(&mut element, &mouse_press(7.0, 7.0), bounds);
    assert_eq!(press.capture_target(), Some(element.id));
    assert!(element.is_pressed());

    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(7.0, 7.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_pressed());
    assert_eq!(binding.try_get(), Some(true));
}

#[test]
fn checkbox_does_not_toggle_when_release_outside_bounds() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);

    let (_, session) = TestCheckboxPress::begin(&mut element, &mouse_press(7.0, 7.0), bounds);
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(50.0, 7.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_pressed());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_does_not_capture_when_press_outside_bounds() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &mouse_press(50.0, 50.0),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert!(!element.is_pressed());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_ignores_non_left_mouse_button() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Right,
            pressed: true,
            x: 7.0,
            y: 7.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert!(!element.is_pressed());
}

#[test]
fn checkbox_toggles_on_space_when_focused() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    focus(&mut element, bounds, true);
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &space_key_event(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::handled());
    assert_eq!(binding.try_get(), Some(true));
    // A second Space toggles back.
    crate::component::AnyElement::on_event(
        &mut element,
        &space_key_event(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_does_not_toggle_on_enter_when_focused() {
    // HTML parity: Enter should not toggle a checkbox; it's reserved for
    // form submit by the surrounding form element.
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    focus(&mut element, bounds, true);
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &enter_key_event(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_keyboard_repeat_does_not_toggle() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    focus(&mut element, bounds, true);
    let event = InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Space),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: true,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    };
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &event,
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_keyboard_with_modifiers_does_not_toggle() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    focus(&mut element, bounds, true);
    let mut modifiers = Modifiers::empty();
    modifiers.control = true;
    let event = InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Space),
            physical_key: PhysicalKey::Unidentified,
            modifiers,
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    };
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &event,
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_space_when_unfocused_is_ignored() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &space_key_event(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_disabled_ignores_mouse_and_keyboard() {
    let binding = test_binding(false);
    let mut element = build_element(Checkbox::new(binding.clone()).disabled(true));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    assert_eq!(
        crate::component::AnyElement::on_event(
            &mut element,
            &mouse_press(7.0, 7.0),
            &EventContext::test_default(),
            bounds
        ),
        EventOutcome::ignored()
    );
    assert_eq!(
        crate::component::AnyElement::on_event(
            &mut element,
            &mouse_release(7.0, 7.0),
            &EventContext::test_default(),
            bounds
        ),
        EventOutcome::ignored()
    );
    assert!(!element.is_pressed());
    assert_eq!(
        crate::component::AnyElement::on_event(
            &mut element,
            &space_key_event(),
            &EventContext::test_default(),
            bounds
        ),
        EventOutcome::ignored()
    );
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_focus_behavior_is_disabled_when_disabled() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = Checkbox::new(test_binding(false))
        .disabled(true)
        .build(&mut ctx);
    assert_eq!(
        Focusable::focus_behavior(&element),
        FocusBehavior::disabled()
    );
}

#[test]
fn checkbox_focus_behavior_is_focusable_by_default() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = Checkbox::new(test_binding(false)).build(&mut ctx);
    assert_eq!(
        Focusable::focus_behavior(&element),
        FocusBehavior::focusable()
    );
}

#[test]
fn checkbox_renders_check_glyph_only_when_checked() {
    let unchecked = build_element(Checkbox::new(test_binding(false)));
    let unchecked_prims = render_at(&unchecked, Size::new(14.0, 14.0));
    let unchecked_lines = unchecked_prims
        .iter()
        .filter(|p| matches!(p, Primitive::Line(_)))
        .count();
    assert_eq!(unchecked_lines, 0);

    let checked = build_element(Checkbox::new(test_binding(true)));
    let checked_prims = render_at(&checked, Size::new(14.0, 14.0));
    let checked_lines = checked_prims
        .iter()
        .filter(|p| matches!(p, Primitive::Line(_)))
        .count();
    // Two `LineSegment`s for the V glyph.
    assert_eq!(checked_lines, 2);
}

#[test]
fn checkbox_focus_ring_renders_only_when_focus_visible() {
    let mut element = build_element(Checkbox::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    let no_focus = render_at(&element, bounds.size);
    let no_focus_shadows = no_focus
        .iter()
        .filter(|p| matches!(p, Primitive::Shadow(_)))
        .count();
    assert_eq!(no_focus_shadows, 0);

    focus(&mut element, bounds, true);
    let focused = render_at(&element, bounds.size);
    let focused_shadows = focused
        .iter()
        .filter(|p| matches!(p, Primitive::Shadow(_)))
        .count();
    assert!(focused_shadows >= 1, "focus halo should emit a shadow");

    // Pointer focus (visible=false) → no halo.
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::FocusVisibilityChanged {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    let pointer_focus = render_at(&element, bounds.size);
    let pointer_shadows = pointer_focus
        .iter()
        .filter(|p| matches!(p, Primitive::Shadow(_)))
        .count();
    assert_eq!(pointer_shadows, 0);

    // Focus lost → halo removed.
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::FocusLost {
            reason: FocusReason::Keyboard,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    let unfocused = render_at(&element, bounds.size);
    let unfocused_shadows = unfocused
        .iter()
        .filter(|p| matches!(p, Primitive::Shadow(_)))
        .count();
    assert_eq!(unfocused_shadows, 0);
}

#[test]
fn disabled_checkbox_still_processes_focus_and_hover_cleanup() {
    let binding = test_binding(false);
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = Checkbox::new(binding.clone()).build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);

    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 7.0,
            y: 7.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    let (_, session) = TestCheckboxPress::begin(&mut element, &mouse_press(7.0, 7.0), bounds);
    focus(&mut element, bounds, true);
    assert!(element.is_hovered());
    assert!(element.is_pressed());
    assert!(element.is_focused());
    assert!(element.is_focus_visible());

    assert!(
        Checkbox::new(binding)
            .disabled(true)
            .rebuild(&mut element, &mut ctx)
    );

    assert_eq!(
        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseLeft {
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        ),
        EventOutcome::handled()
    );
    assert!(!element.is_hovered());
    assert!(!element.is_pressed());

    assert_eq!(
        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::FocusLost {
                reason: FocusReason::Removed,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        ),
        EventOutcome::handled()
    );
    assert!(!element.is_focused());
    assert!(!element.is_focus_visible());
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(7.0, 7.0),
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn checkbox_calls_on_toggle_with_new_state() {
    let binding = test_binding(false);
    let observed = Arc::new(parking_lot::Mutex::new(Vec::<bool>::new()));
    let observed_clone = observed.clone();
    let mut element = build_element(
        Checkbox::new(binding.clone()).on_toggle(move |new| observed_clone.lock().push(new)),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);

    let (_, session) = TestCheckboxPress::begin(&mut element, &mouse_press(7.0, 7.0), bounds);
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(7.0, 7.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert_eq!(observed.lock().clone(), vec![true]);

    let (_, session) = TestCheckboxPress::begin(&mut element, &mouse_press(7.0, 7.0), bounds);
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(7.0, 7.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert_eq!(observed.lock().clone(), vec![true, false]);
}

#[test]
fn checkbox_state_resolves_per_state_styling() {
    // Build twice — once unchecked and once checked — and verify the
    // background fill changes.
    let unchecked = build_element(Checkbox::new(test_binding(false)));
    let checked = build_element(Checkbox::new(test_binding(true)));
    let unchecked_bg = render_at(&unchecked, Size::new(14.0, 14.0))
        .into_iter()
        .find_map(|p| {
            if let Primitive::Rect(r) = p {
                Some(r)
            } else {
                None
            }
        })
        .expect("rect");
    let checked_bg = render_at(&checked, Size::new(14.0, 14.0))
        .into_iter()
        .find_map(|p| {
            if let Primitive::Rect(r) = p {
                Some(r)
            } else {
                None
            }
        })
        .expect("rect");
    assert_ne!(unchecked_bg.fill, checked_bg.fill);
}

#[test]
fn checkbox_hover_changes_background() {
    let mut element = build_element(Checkbox::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    let idle_bg = render_at(&element, bounds.size)
        .into_iter()
        .find_map(|p| {
            if let Primitive::Rect(r) = p {
                Some(r)
            } else {
                None
            }
        })
        .expect("rect");
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 7.0,
            y: 7.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    let hovered_bg = render_at(&element, bounds.size)
        .into_iter()
        .find_map(|p| {
            if let Primitive::Rect(r) = p {
                Some(r)
            } else {
                None
            }
        })
        .expect("rect");
    assert_ne!(idle_bg.fill, hovered_bg.fill);
}

#[test]
fn checkbox_mouse_moved_outside_clears_hover() {
    let mut element = build_element(Checkbox::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseMoved {
            x: 7.0,
            y: 7.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.is_hovered());
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseMoved {
            x: 50.0,
            y: 50.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_hovered());
}

#[test]
fn checkbox_mouse_left_clears_hover_and_pressed() {
    let mut element = build_element(Checkbox::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    let (_, session) = TestCheckboxPress::begin(&mut element, &mouse_press(7.0, 7.0), bounds);
    assert!(element.is_pressed());
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_hovered());
    assert!(!element.is_pressed());
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(7.0, 7.0),
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn checkbox_with_label_extends_click_target_to_label() {
    // Click-on-label fires via the gesture-arena Tap event (Clickable
    // listens on `on_gesture`, not raw mouse events). Simulate a
    // synthesised Tap inside the label region — the binding should toggle.
    let binding = test_binding(false);
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Checkbox::new(binding.clone()).with_label("Stay signed in");
    assert_eq!(view.label_text(), "Stay signed in");
    let mut element = view.build(&mut build_ctx);

    // layout-v2: single-pass `layout` measures and positions the label
    // stack; the old explicit `layout_children` pass is gone.
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(400.0, 100.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);

    let click = Gesture::Tap {
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        position: LayoutPoint::new(size.width - 5.0, size.height * 0.5),
        count: 1,
    };
    let result = crate::component::AnyElement::on_gesture(
        &mut element,
        &click,
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::handled());
    assert_eq!(binding.try_get(), Some(true));
}

#[test]
fn checkbox_with_label_disabled_does_not_toggle_on_label_click() {
    let binding = test_binding(false);
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Checkbox::new(binding.clone())
        .disabled(true)
        .with_label("Stay signed in");
    let mut element = view.build(&mut build_ctx);

    // layout-v2: single-pass `layout` measures and positions the label
    // stack; the old explicit `layout_children` pass is gone.
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(400.0, 100.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);

    // Even though Clickable will fire its on_click callback, the `with_label`
    // closure short-circuits when `disabled` so the binding stays false.
    let click = Gesture::Tap {
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        position: LayoutPoint::new(size.width - 5.0, size.height * 0.5),
        count: 1,
    };
    crate::component::AnyElement::on_gesture(
        &mut element,
        &click,
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn checkbox_with_label_calls_on_toggle() {
    let binding = test_binding(false);
    let observed = Arc::new(AtomicBool::new(false));
    let observed_clone = observed.clone();
    let view = Checkbox::new(binding.clone())
        .on_toggle(move |new| observed_clone.store(new, Ordering::SeqCst))
        .with_label("Stay signed in");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = view.build(&mut build_ctx);
    // layout-v2: single-pass `layout` measures and positions the label
    // stack; the old explicit `layout_children` pass is gone.
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(400.0, 100.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);

    let click = Gesture::Tap {
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        position: LayoutPoint::new(size.width - 5.0, size.height * 0.5),
        count: 1,
    };
    crate::component::AnyElement::on_gesture(
        &mut element,
        &click,
        &EventContext::test_default(),
        bounds,
    );
    assert!(observed.load(Ordering::SeqCst));
}

#[test]
fn checkbox_accessibility_role_is_checkbox() {
    let element = build_element(Checkbox::new(test_binding(false)));
    let node = Accessible::accessibility(&element).expect("accessibility node");
    assert_eq!(node.role, AccessibilityRole::CheckBox);
    let counter = AtomicU32::new(0);
    counter.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn checkbox_accessibility_state_reflects_checked_focused_disabled() {
    let mut element = build_element(Checkbox::new(test_binding(true)));
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 14.0);
    focus(&mut element, bounds, true);
    let node = Accessible::accessibility(&element).expect("accessibility node");
    assert!(node.state.selected);
    assert_eq!(node.state.toggled, Some(true));
    assert!(node.state.focused);
    assert!(!node.state.disabled);

    let disabled = build_element(Checkbox::new(test_binding(false)).disabled(true));
    let node = Accessible::accessibility(&disabled).expect("accessibility node");
    assert!(node.state.disabled);
    // Disabled element has no Press/Focus actions.
    assert!(
        !node
            .actions
            .iter()
            .any(|a| matches!(a, AccessibilityAction::Press))
    );
}

#[test]
fn checkbox_accessibility_label_propagates() {
    let element =
        build_element(Checkbox::new(test_binding(false)).accessibility_label("Remember me"));
    let node = Accessible::accessibility(&element).expect("accessibility node");
    assert_eq!(node.name.as_deref(), Some("Remember me"));
}

#[test]
fn checkbox_with_label_sets_accessibility_label() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = Checkbox::new(test_binding(false))
        .with_label("Stay signed in")
        .build(&mut ctx);
    let hstack = Element::children(&element)
        .first()
        .expect("clickable should wrap the label stack");
    let checkbox = hstack
        .children()
        .first()
        .expect("label stack should start with the checkbox");
    let node = checkbox
        .accessibility()
        .expect("checkbox accessibility node");
    assert_eq!(node.name.as_deref(), Some("Stay signed in"));
}

#[test]
fn checkbox_with_label_preserves_explicit_accessibility_label() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = Checkbox::new(test_binding(false))
        .accessibility_label("Remember this device")
        .with_label("Stay signed in")
        .build(&mut ctx);
    let hstack = Element::children(&element)
        .first()
        .expect("clickable should wrap the label stack");
    let checkbox = hstack
        .children()
        .first()
        .expect("label stack should start with the checkbox");
    let node = checkbox
        .accessibility()
        .expect("checkbox accessibility node");
    assert_eq!(node.name.as_deref(), Some("Remember this device"));
}

#[test]
fn checkbox_flexibility_is_fixed() {
    let element = build_element(Checkbox::new(test_binding(false)));
    assert_eq!(Element::flexibility(&element), Flexibility::Fixed);
}

#[test]
fn checkbox_children_are_empty() {
    let element = build_element(Checkbox::new(test_binding(false)));
    let element_dyn: &dyn AnyElement = &element;
    assert!(element_dyn.children().is_empty());
    assert!(element_dyn.cached_child_bounds().is_empty());
}

#[test]
fn checkbox_rebuild_updates_disabled_and_style() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let binding = test_binding(false);
    let mut element = Checkbox::new(binding.clone()).build(&mut ctx);
    let new_view = Checkbox::new(binding.clone()).disabled(true);
    let changed = new_view.rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert!(element.disabled);
    let same = Checkbox::new(binding).disabled(true);
    let unchanged = same.rebuild(&mut element, &mut ctx);
    assert!(!unchanged);
}
