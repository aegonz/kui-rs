use super::*;
use crate::accessibility::AccessibilityRole;
use crate::component::{AnyElement, EventTimestamp, FocusReason};
use crate::environment::Environment;
use crate::input::{Modifiers, MouseButton, PhysicalKey};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn build_link(view: Link) -> LinkElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

fn click_at(x: f32, y: f32, pressed: bool) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        x,
        y,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn enter_press() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Enter),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

fn space_press() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Space),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: Some(" ".to_string()),
        },
        timestamp: EventTimestamp::now(),
    }
}

fn focus_gain(visible: bool) -> InputEvent {
    InputEvent::FocusGained {
        visible,
        reason: FocusReason::Programmatic,
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn accessibility_node_has_link_role_and_label() {
    let element = build_link(Link::new("Docs"));
    let node = AnyElement::accessibility(&element).expect("link exposes a11y");
    assert_eq!(node.role, AccessibilityRole::Link);
    assert_eq!(node.name.as_deref(), Some("Docs"));
}

#[test]
fn href_appears_as_accessibility_value() {
    let element = build_link(Link::new("Docs").href("https://example.com/docs"));
    let node = AnyElement::accessibility(&element).unwrap();
    assert_eq!(node.value.as_deref(), Some("https://example.com/docs"));
}

#[test]
fn click_release_inside_bounds_invokes_on_open_with_href() {
    let captured = Arc::new(parking_lot::Mutex::new(String::new()));
    let captured_clone = captured.clone();
    let mut element = build_link(Link::new("Docs").href("https://example.com").on_open(
        move |href| {
            *captured_clone.lock() = href.to_string();
        },
    ));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0, true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0, false),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(captured.lock().as_str(), "https://example.com");
}

#[test]
fn click_release_outside_does_not_invoke_on_open() {
    let count = Arc::new(AtomicUsize::new(0));
    let count_clone = count.clone();
    let mut element = build_link(Link::new("Docs").on_open(move |_| {
        count_clone.fetch_add(1, Ordering::Relaxed);
    }));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0, true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(200.0, 200.0, false),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(count.load(Ordering::Relaxed), 0);
}

#[test]
fn enter_when_focused_activates_link() {
    let fired = Arc::new(AtomicBool::new(false));
    let fired_clone = fired.clone();
    let mut element =
        build_link(Link::new("Docs").on_open(move |_| fired_clone.store(true, Ordering::Relaxed)));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    let outcome = crate::component::AnyElement::on_event(
        &mut element,
        &enter_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(outcome.is_handled());
    assert!(fired.load(Ordering::Relaxed));
}

#[test]
fn space_when_focused_activates_link() {
    let fired = Arc::new(AtomicBool::new(false));
    let fired_clone = fired.clone();
    let mut element =
        build_link(Link::new("Docs").on_open(move |_| fired_clone.store(true, Ordering::Relaxed)));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &space_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(fired.load(Ordering::Relaxed));
}

#[test]
fn disabled_link_is_not_focusable_and_ignores_click() {
    let fired = Arc::new(AtomicBool::new(false));
    let fired_clone = fired.clone();
    let mut element = build_link(
        Link::new("Docs")
            .disabled(true)
            .on_open(move |_| fired_clone.store(true, Ordering::Relaxed)),
    );
    assert!(!Focusable::focus_behavior(&element).can_focus());
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0, true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0, false),
        &EventContext::test_default(),
        bounds,
    );
    assert!(!fired.load(Ordering::Relaxed));
}

#[test]
fn on_open_called_with_empty_string_when_no_href() {
    let captured = Arc::new(parking_lot::Mutex::new("not called".to_string()));
    let captured_clone = captured.clone();
    let mut element = build_link(Link::new("Docs").on_open(move |href| {
        *captured_clone.lock() = href.to_string();
    }));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0, true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0, false),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(captured.lock().as_str(), "");
}

#[test]
fn rebuild_with_changed_label_returns_changed() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = Link::new("Docs").build(&mut ctx);
    let changed = Link::new("Documentation").rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert_eq!(element.label, "Documentation");
}

#[test]
fn cursor_style_is_pointer_when_enabled() {
    let element = build_link(Link::new("Docs"));
    assert_eq!(Element::cursor_style(&element), Some(CursorStyle::Pointer));
}

#[test]
fn cursor_style_is_default_when_disabled() {
    let element = build_link(Link::new("Docs").disabled(true));
    assert_eq!(Element::cursor_style(&element), Some(CursorStyle::Default));
}

// The link paints its label only: no focus ring and no hover state. Its focus
// feeds the accessibility node, so a focus change marks it for rebuild, and
// no focus or hover notification marks it for paint.
#[test]
fn focus_and_hover_notifications_mark_no_paint() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let mut element = Link::new("Docs").build(&mut ctx);
    let id = Element::element_id(&element);
    let _ = harness.registry.drain_all();
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    let timestamp = EventTimestamp::now();

    for (event, rebuilds, name) in [
        (focus_gain(true), true, "focus gained"),
        (
            InputEvent::FocusVisibilityChanged {
                reason: FocusReason::Pointer,
                visible: false,
                timestamp,
            },
            false,
            "focus hidden",
        ),
        (
            InputEvent::PointerEntered {
                x: 5.0,
                y: 5.0,
                timestamp,
            },
            false,
            "pointer entered",
        ),
        (InputEvent::MouseLeft { timestamp }, false, "pointer left"),
        (
            InputEvent::FocusLost {
                reason: FocusReason::Pointer,
                timestamp,
            },
            true,
            "focus lost",
        ),
    ] {
        let outcome =
            AnyElement::on_event(&mut element, &event, &EventContext::test_default(), bounds);
        assert_eq!(outcome, EventOutcome::handled(), "{name}");
        let (rebuild, paint) = harness.registry.drain_all();
        assert_eq!(rebuild.contains(&id), rebuilds, "{name}");
        assert!(
            !paint.contains(&id),
            "{name}: the link paints nothing from it"
        );
    }
}
