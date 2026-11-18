use super::*;
use crate::accessibility::AccessibilityRole;
use crate::component::AnyElement;
use crate::component::{EventTimestamp, FocusReason, PointerSignalEvent};
use crate::environment::{Environment, KuiControlTheme};
use crate::gesture::Gesture;
use crate::input::{
    Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey, ScrollDelta,
};
use crate::layout::{LayoutOwner, Point as LayoutPoint};
use crate::render::Primitive;
use crate::state::Binding;
use crate::style::{Color, Paint};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

struct TestControlTheme;

impl KuiControlTheme for TestControlTheme {
    fn button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::default()
    }

    fn primary_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::primary()
    }

    fn destructive_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::destructive()
    }

    fn text_field(&self) -> crate::component::primitives::TextFieldStyle {
        crate::component::primitives::TextFieldStyle::default()
    }

    fn menu_colors(&self) -> crate::composites::MenuColors {
        crate::composites::MenuColors::default()
    }

    fn tab_bar(&self) -> crate::component::data::TabBarStyle {
        crate::component::data::TabBarStyle::default()
    }

    fn switch(&self) -> SwitchStyle {
        SwitchStyle {
            track_background: Color::RED,
            ..SwitchStyle::default()
        }
    }
}

fn themed_environment() -> Environment {
    let mut env = Environment::new();
    env.insert(Arc::new(TestControlTheme) as Arc<dyn KuiControlTheme>);
    env
}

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

fn build_element(switch: Switch) -> SwitchElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    switch.build(&mut ctx)
}

#[test]
fn external_binding_write_uses_exact_paint_and_accessibility_edge() {
    let is_on = test_binding(false);
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = Switch::new(is_on.clone()).build(&mut ctx);
    assert_eq!(is_on.dependency_edge_count(), 1);
    harness.registry.clear();

    is_on.set(true);

    assert!(harness.registry.is_paint_only(element.id));
    assert!(!harness.registry.is_dirty(element.id));
    assert!(harness.registry.is_accessibility_changed(element.id));
}

struct LocalSwitchResolver<'a> {
    element: &'a mut SwitchElement,
    bounds: Rect,
}

impl crate::interaction::HolderResolver for LocalSwitchResolver<'_> {
    fn resolve_holder(&mut self, _id: ElementId) -> Option<crate::interaction::HolderRef<'_>> {
        Some(crate::interaction::HolderRef {
            element: self.element as &mut dyn std::any::Any,
            bounds: self.bounds,
        })
    }
}

struct TestSwitchPress {
    session: crate::interaction::PointerSession,
}

impl TestSwitchPress {
    fn begin(
        element: &mut SwitchElement,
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
        element: &mut SwitchElement,
        bounds: Rect,
        cursor: LayoutPoint,
        reason: crate::interaction::SessionEndReason,
    ) {
        let holder = self.session.holder;
        let mut resolver = LocalSwitchResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(cursor, holder).with_resolver(&mut resolver);
        self.session.handler.on_end(&mut ctx, reason);
    }
}

fn render_at(element: &SwitchElement, size: Size) -> Vec<Primitive> {
    let mut render_ctx = RenderContext::new();
    Element::render(element, &mut render_ctx, size);
    render_ctx.into_primitives()
}

fn focus(element: &mut SwitchElement, bounds: Rect, visible: bool) {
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

fn released_space_key_event() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Released {
            key: Key::Named(NamedKey::Space),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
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

fn rect_primitives(primitives: &[Primitive]) -> Vec<&crate::render::RectPrimitive> {
    primitives
        .iter()
        .filter_map(|primitive| {
            if let Primitive::Rect(rect) = primitive {
                Some(rect)
            } else {
                None
            }
        })
        .collect()
}

fn solid_fill(primitive: &crate::render::RectPrimitive) -> Color {
    match primitive.fill.as_ref() {
        Some(Paint::Solid(color)) => *color,
        other => panic!("expected solid fill, got {other:?}"),
    }
}

#[test]
fn switch_default_style_matches_track_size() {
    let style = SwitchStyle::default();
    assert_eq!(style.size, Size::new(44.0, 24.0));
    assert!((style.thumb_inset - 3.0).abs() < f32::EPSILON);
    assert!(!style.focus_shadows.is_empty());
    let _alias_style: ToggleStyle = SwitchStyle::new();
}

#[test]
fn switch_layout_returns_style_size() {
    let env = Environment::new();
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = build_element(Switch::new(test_binding(false)));
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    assert_eq!(size, Size::new(44.0, 24.0));
}

#[test]
fn switch_cursor_reflects_enabled_state() {
    let enabled = build_element(Switch::new(test_binding(false)));
    assert_eq!(Element::cursor_style(&enabled), Some(CursorStyle::Pointer));

    let disabled = build_element(Switch::new(test_binding(false)).disabled(true));
    assert_eq!(
        Element::cursor_style(&disabled),
        Some(CursorStyle::NotAllowed)
    );
}

#[test]
fn switch_layout_uses_custom_size() {
    let env = Environment::new();
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = build_element(Switch::new(test_binding(false)).style(SwitchStyle {
        size: Size::new(52.0, 28.0),
        ..SwitchStyle::default()
    }));
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    assert_eq!(size, Size::new(52.0, 28.0));
}

#[test]
fn switch_uses_control_theme_defaults() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = Switch::new(test_binding(false)).build(&mut ctx);
    assert_eq!(element.style.track_background, Color::RED);
}

#[test]
fn explicit_switch_style_overrides_control_theme() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let style = SwitchStyle {
        track_background: Color::CYAN,
        ..SwitchStyle::default()
    };
    let element = Switch::new(test_binding(false))
        .style(style)
        .build(&mut ctx);
    assert_eq!(element.style.track_background, Color::CYAN);
}

#[test]
fn switch_build_uses_context_state_storage_when_available() {
    let env = Environment::new();
    let h = crate::test_redraw::test_redraw_harness();
    let mut ctx = BuildContext::with_state_support(&env, h.registry, h.storage, h.signal);

    let element = Switch::new(test_binding(false)).build(&mut ctx);

    assert!(!element.is_hovered());
    assert!(!element.is_pressed());
    assert!(!element.is_focused());
    assert!(!element.is_focus_visible());
}

#[test]
fn switch_toggles_on_left_release_inside_bounds() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);

    let (press, session) = TestSwitchPress::begin(&mut element, &mouse_press(12.0, 12.0), bounds);
    assert_eq!(press.capture_target(), Some(element.id));
    assert!(element.is_pressed());

    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(12.0, 12.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_pressed());
    assert_eq!(binding.try_get(), Some(true));
}

#[test]
fn switch_does_not_toggle_when_release_outside_bounds() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);

    let (_, session) = TestSwitchPress::begin(&mut element, &mouse_press(12.0, 12.0), bounds);
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(80.0, 12.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_pressed());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn switch_does_not_capture_when_press_outside_bounds() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);

    let result = crate::component::AnyElement::on_event(
        &mut element,
        &mouse_press(80.0, 12.0),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert!(!element.is_pressed());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn switch_ignores_non_left_mouse_button() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseButton {
            button: MouseButton::Right,
            pressed: true,
            x: 12.0,
            y: 12.0,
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
fn switch_toggles_on_space_when_focused() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    focus(&mut element, bounds, true);

    let result = crate::component::AnyElement::on_event(
        &mut element,
        &space_key_event(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::handled());
    assert_eq!(binding.try_get(), Some(true));

    crate::component::AnyElement::on_event(
        &mut element,
        &space_key_event(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn switch_does_not_toggle_on_enter_when_focused() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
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
fn switch_keyboard_repeat_does_not_toggle() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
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
fn switch_keyboard_with_modifiers_does_not_toggle() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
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
fn switch_space_when_unfocused_is_ignored() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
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
fn switch_key_release_when_focused_is_ignored() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    focus(&mut element, bounds, true);

    let result = crate::component::AnyElement::on_event(
        &mut element,
        &released_space_key_event(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn switch_disabled_ignores_mouse_keyboard_and_focus() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()).disabled(true));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    assert_eq!(
        crate::component::AnyElement::on_event(
            &mut element,
            &mouse_press(12.0, 12.0),
            &EventContext::test_default(),
            bounds
        ),
        EventOutcome::ignored()
    );
    assert_eq!(
        crate::component::AnyElement::on_event(
            &mut element,
            &space_key_event(),
            &EventContext::test_default(),
            bounds
        ),
        EventOutcome::ignored()
    );
    assert_eq!(
        Focusable::focus_behavior(&element),
        FocusBehavior::disabled()
    );
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn switch_focus_behavior_is_focusable_by_default() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let element = Switch::new(test_binding(false)).build(&mut ctx);
    assert_eq!(
        Focusable::focus_behavior(&element),
        FocusBehavior::focusable()
    );
}

#[test]
fn switch_focus_ring_renders_only_when_focus_visible() {
    let mut element = build_element(Switch::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    let no_focus = render_at(&element, bounds.size);
    let no_focus_shadows = no_focus
        .iter()
        .filter(|p| matches!(p, Primitive::Shadow(_)))
        .count();
    assert_eq!(no_focus_shadows, 1);

    focus(&mut element, bounds, true);
    let focused = render_at(&element, bounds.size);
    let focused_shadows = focused
        .iter()
        .filter(|p| matches!(p, Primitive::Shadow(_)))
        .count();
    assert_eq!(focused_shadows, 2);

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
    assert!(element.is_focused());
    assert!(!element.is_focus_visible());
    let pointer_focus = render_at(&element, bounds.size);
    let pointer_shadows = pointer_focus
        .iter()
        .filter(|p| matches!(p, Primitive::Shadow(_)))
        .count();
    assert_eq!(pointer_shadows, 1);

    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::FocusLost {
            reason: FocusReason::Keyboard,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_focused());
    assert!(!element.is_focus_visible());
}

#[test]
fn disabled_switch_still_processes_focus_and_hover_cleanup() {
    let binding = test_binding(false);
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = Switch::new(binding.clone()).build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);

    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 12.0,
            y: 12.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    let (_, session) = TestSwitchPress::begin(&mut element, &mouse_press(12.0, 12.0), bounds);
    focus(&mut element, bounds, true);
    assert!(element.is_hovered());
    assert!(element.is_pressed());
    assert!(element.is_focused());
    assert!(element.is_focus_visible());

    assert!(
        Switch::new(binding)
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
        LayoutPoint::new(12.0, 12.0),
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn switch_thumb_moves_when_on() {
    let off = build_element(Switch::new(test_binding(false)));
    let on = build_element(Switch::new(test_binding(true)));
    let off_primitives = render_at(&off, Size::new(44.0, 24.0));
    let on_primitives = render_at(&on, Size::new(44.0, 24.0));
    let off_rects = rect_primitives(&off_primitives);
    let on_rects = rect_primitives(&on_primitives);
    assert_eq!(off_rects.len(), 2);
    assert_eq!(on_rects.len(), 2);
    assert!(on_rects[1].bounds.origin.x > off_rects[1].bounds.origin.x);
}

#[test]
fn switch_state_resolves_per_state_styling() {
    let off = build_element(Switch::new(test_binding(false)));
    let on = build_element(Switch::new(test_binding(true)));
    let off_primitives = render_at(&off, Size::new(44.0, 24.0));
    let on_primitives = render_at(&on, Size::new(44.0, 24.0));
    let off_rects = rect_primitives(&off_primitives);
    let on_rects = rect_primitives(&on_primitives);
    assert_ne!(solid_fill(off_rects[0]), solid_fill(on_rects[0]));
    assert_ne!(solid_fill(off_rects[1]), solid_fill(on_rects[1]));
}

#[test]
fn switch_hover_changes_track_background() {
    let mut element = build_element(Switch::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    let idle_primitives = render_at(&element, bounds.size);
    let idle_rects = rect_primitives(&idle_primitives);
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 12.0,
            y: 12.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.is_hovered());
    let hovered_primitives = render_at(&element, bounds.size);
    let hovered_rects = rect_primitives(&hovered_primitives);
    assert_ne!(solid_fill(idle_rects[0]), solid_fill(hovered_rects[0]));
}

#[test]
fn switch_hover_changes_on_track_background() {
    let mut element = build_element(Switch::new(test_binding(true)));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 12.0,
            y: 12.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    let hovered_primitives = render_at(&element, bounds.size);
    let hovered_rects = rect_primitives(&hovered_primitives);
    assert_eq!(
        solid_fill(hovered_rects[0]),
        element.style.track_background_on_hovered
    );
}

#[test]
fn switch_mouse_moved_outside_clears_hover() {
    let mut element = build_element(Switch::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseMoved {
            x: 12.0,
            y: 12.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.is_hovered());
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseMoved {
            x: 80.0,
            y: 12.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_hovered());
}

#[test]
fn switch_mouse_left_clears_hover_and_pressed() {
    let mut element = build_element(Switch::new(test_binding(false)));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    let (_, session) = TestSwitchPress::begin(&mut element, &mouse_press(12.0, 12.0), bounds);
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
        LayoutPoint::new(12.0, 12.0),
        crate::interaction::SessionEndReason::ExternalCancel,
    );
}

#[test]
fn switch_ignores_scroll_events() {
    let binding = test_binding(false);
    let mut element = build_element(Switch::new(binding.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);

    let result = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &PointerSignalEvent::Scroll {
            delta: ScrollDelta::Lines { x: 0.0, y: -1.0 },
            x: 12.0,
            y: 12.0,
            timestamp: EventTimestamp::now(),
        },
        bounds,
    );

    assert_eq!(result, EventOutcome::ignored());
    assert_eq!(binding.try_get(), Some(false));
    assert!(!element.is_pressed());
}

#[test]
fn switch_disabled_uses_disabled_colors() {
    let element = build_element(Switch::new(test_binding(true)).disabled(true));
    let primitives = render_at(&element, Size::new(44.0, 24.0));
    let rects = rect_primitives(&primitives);
    assert_eq!(
        solid_fill(rects[0]),
        element.style.track_background_disabled
    );
    assert_eq!(solid_fill(rects[1]), element.style.thumb_color_disabled);
}

#[test]
fn switch_calls_on_toggle_with_new_state() {
    let binding = test_binding(false);
    let observed = Arc::new(parking_lot::Mutex::new(Vec::<bool>::new()));
    let observed_clone = observed.clone();
    let mut element = build_element(
        Switch::new(binding.clone()).on_toggle(move |new| observed_clone.lock().push(new)),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);

    let (_, session) = TestSwitchPress::begin(&mut element, &mouse_press(12.0, 12.0), bounds);
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(12.0, 12.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert_eq!(observed.lock().clone(), vec![true]);

    let (_, session) = TestSwitchPress::begin(&mut element, &mouse_press(12.0, 12.0), bounds);
    session.end(
        &mut element,
        bounds,
        LayoutPoint::new(12.0, 12.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert_eq!(observed.lock().clone(), vec![true, false]);
}

#[test]
fn switch_with_label_extends_click_target_to_label() {
    let binding = test_binding(false);
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Switch::new(binding.clone()).with_label("Live updates");
    assert_eq!(view.label_text(), "Live updates");
    let mut element = view.build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions the label child too, so the
    // extended click target is live without a separate `layout_children`.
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
fn switch_with_label_disabled_does_not_toggle_on_label_click() {
    let binding = test_binding(false);
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Switch::new(binding.clone())
        .disabled(true)
        .with_label("Live updates");
    let mut element = view.build(&mut build_ctx);
    // layout-v2: single-pass `layout` positions the label child.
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
    assert_eq!(binding.try_get(), Some(false));
}

#[test]
fn switch_with_label_calls_on_toggle() {
    let binding = test_binding(false);
    let observed = Arc::new(AtomicBool::new(false));
    let observed_clone = observed.clone();
    let view = Switch::new(binding.clone())
        .on_toggle(move |new| observed_clone.store(new, Ordering::SeqCst))
        .with_label("Live updates");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = view.build(&mut build_ctx);
    // layout-v2: single-pass `layout` positions the label child.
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
fn switch_with_label_preserves_explicit_accessibility_label_and_rebuilds() {
    let binding = test_binding(false);
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let view = Switch::new(binding)
        .accessibility_label("Custom accessibility")
        .with_label("Visible label");
    assert_eq!(view.label_text(), "Visible label");

    let mut element = view.build(&mut ctx);
    let changed = view.rebuild(&mut element, &mut ctx);

    assert!(!changed);
}

#[test]
fn switch_accessibility_role_state_label_and_actions() {
    let mut element =
        build_element(Switch::new(test_binding(true)).accessibility_label("Live updates"));
    let bounds = Rect::from_xywh(0.0, 0.0, 44.0, 24.0);
    focus(&mut element, bounds, true);
    let node = Accessible::accessibility(&element).expect("accessibility node");
    assert_eq!(node.role, AccessibilityRole::Switch);
    assert_eq!(node.name.as_deref(), Some("Live updates"));
    assert_eq!(node.value.as_deref(), Some("on"));
    assert_eq!(node.state.toggled, Some(true));
    assert!(node.state.focused);
    assert!(
        node.actions
            .iter()
            .any(|a| matches!(a, AccessibilityAction::Press))
    );

    let disabled = build_element(Switch::new(test_binding(false)).disabled(true));
    let node = Accessible::accessibility(&disabled).expect("accessibility node");
    assert_eq!(node.value.as_deref(), Some("off"));
    assert!(node.state.disabled);
    assert!(
        !node
            .actions
            .iter()
            .any(|a| matches!(a, AccessibilityAction::Press))
    );
}

#[test]
fn switch_flexibility_and_children_are_fixed_and_empty() {
    let element = build_element(Switch::new(test_binding(false)));
    let element_dyn: &dyn AnyElement = &element;
    let _ = Element::element_id(&element);
    assert_eq!(Element::flexibility(&element), Flexibility::Fixed);
    assert!(Accessible::is_semantic_boundary(&element));
    assert!(element_dyn.children().is_empty());
    assert!(element_dyn.cached_child_bounds().is_empty());
}

#[test]
fn switch_mutable_children_and_dirty_flags_are_exposed() {
    let mut element = build_element(Switch::new(test_binding(false)));

    assert!(Element::children_mut(&mut element).is_empty());
    assert!(Element::dirty_flags(&element).rebuild_needed());
    Element::dirty_flags_mut(&mut element)
        .expect("switch exposes dirty flags")
        .clear_all();
    assert!(Element::dirty_flags(&element).is_clean());
}

#[test]
fn switch_rebuild_updates_disabled_style_and_label() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let binding = test_binding(false);
    let mut element = Switch::new(binding.clone()).build(&mut ctx);
    let new_view = Switch::new(binding.clone())
        .disabled(true)
        .accessibility_label("Updated")
        .style(SwitchStyle {
            track_background: Color::YELLOW,
            ..SwitchStyle::default()
        });
    let changed = new_view.rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert!(element.disabled);
    assert_eq!(element.accessibility_label.as_deref(), Some("Updated"));
    assert_eq!(element.style.track_background, Color::YELLOW);

    let same = Switch::new(binding)
        .disabled(true)
        .accessibility_label("Updated")
        .style(SwitchStyle {
            track_background: Color::YELLOW,
            ..SwitchStyle::default()
        });
    let unchanged = same.rebuild(&mut element, &mut ctx);
    assert!(!unchanged);
}
