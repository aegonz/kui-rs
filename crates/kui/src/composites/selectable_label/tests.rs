use super::*;
use crate::accessibility::AccessibilityRole;
use crate::app::MemoryClipboardService;
use crate::component::{AnyElement, ComponentServices, EventTimestamp, FocusReason};
use crate::environment::Environment;
use crate::input::{Modifiers, MouseButton, PhysicalKey};

fn build_label_with_clipboard(
    view: SelectableLabel,
) -> (SelectableLabelElement, Arc<dyn ClipboardService>) {
    let clipboard: Arc<dyn ClipboardService> = MemoryClipboardService::shared();
    let services = ComponentServices::new().with_clipboard(clipboard.clone());
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    ctx.set_services(services);
    let element = view.build(&mut ctx);
    (element, clipboard)
}

fn build_label(view: SelectableLabel) -> SelectableLabelElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

fn key(named: NamedKey, modifiers: Modifiers, text: Option<&str>) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(named),
            physical_key: PhysicalKey::Unidentified,
            modifiers,
            repeat: false,
            text: text.map(str::to_string),
        },
        timestamp: EventTimestamp::now(),
    }
}

fn char_key(c: char, modifiers: Modifiers) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Character(c),
            physical_key: PhysicalKey::Unidentified,
            modifiers,
            repeat: false,
            text: Some(c.to_string()),
        },
        timestamp: EventTimestamp::now(),
    }
}

fn focus_gain() -> InputEvent {
    InputEvent::FocusGained {
        visible: true,
        reason: FocusReason::Programmatic,
        timestamp: EventTimestamp::now(),
    }
}

fn click_at(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn accessibility_role_is_text_with_label() {
    let element = build_label(SelectableLabel::new("Hello, world"));
    let node = AnyElement::accessibility(&element).expect("a11y node");
    assert_eq!(node.role, AccessibilityRole::Text);
    assert_eq!(node.name.as_deref(), Some("Hello, world"));
}

#[test]
fn label_is_focusable() {
    let element = build_label(SelectableLabel::new("Hi"));
    assert!(Focusable::focus_behavior(&element).can_focus());
}

#[test]
fn cmd_a_when_focused_marks_selected() {
    let mut element = build_label(SelectableLabel::new("Hi"));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let modifiers = Modifiers {
        super_key: true,
        ..Modifiers::default()
    };
    let outcome = crate::component::AnyElement::on_event(
        &mut element,
        &char_key('a', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    assert!(outcome.is_handled());
    assert!(element.selected_all.try_get().unwrap_or(false));
    let node = AnyElement::accessibility(&element).unwrap();
    assert!(node.state.selected);
}

#[test]
fn ctrl_a_also_marks_selected() {
    let mut element = build_label(SelectableLabel::new("Hi"));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let modifiers = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    crate::component::AnyElement::on_event(
        &mut element,
        &char_key('a', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.selected_all.try_get().unwrap_or(false));
}

#[test]
fn cmd_c_after_select_all_writes_clipboard() {
    let (mut element, clipboard) = build_label_with_clipboard(SelectableLabel::new("payload"));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let modifiers = Modifiers {
        super_key: true,
        ..Modifiers::default()
    };
    crate::component::AnyElement::on_event(
        &mut element,
        &char_key('a', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &char_key('c', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(clipboard.read_text().unwrap(), "payload");
}

#[test]
fn cmd_c_without_selection_does_not_copy() {
    let (mut element, clipboard) = build_label_with_clipboard(SelectableLabel::new("payload"));
    clipboard.write_text("seed").unwrap();
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let modifiers = Modifiers {
        super_key: true,
        ..Modifiers::default()
    };
    crate::component::AnyElement::on_event(
        &mut element,
        &char_key('c', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(clipboard.read_text().unwrap(), "seed");
}

#[test]
fn escape_clears_selection() {
    let mut element = build_label(SelectableLabel::new("Hi"));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let modifiers = Modifiers {
        super_key: true,
        ..Modifiers::default()
    };
    crate::component::AnyElement::on_event(
        &mut element,
        &char_key('a', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::Escape, Modifiers::default(), None),
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.selected_all.try_get().unwrap_or(true));
}

#[test]
fn click_inside_bounds_clears_selection() {
    let mut element = build_label(SelectableLabel::new("Hi"));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let modifiers = Modifiers {
        super_key: true,
        ..Modifiers::default()
    };
    crate::component::AnyElement::on_event(
        &mut element,
        &char_key('a', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(10.0, 10.0),
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.selected_all.try_get().unwrap_or(true));
}

#[test]
fn focus_lost_clears_selection() {
    let mut element = build_label(SelectableLabel::new("Hi"));
    let bounds = Rect::from_xywh(0.0, 0.0, 80.0, 20.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let modifiers = Modifiers {
        super_key: true,
        ..Modifiers::default()
    };
    crate::component::AnyElement::on_event(
        &mut element,
        &char_key('a', modifiers),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::FocusLost {
            reason: FocusReason::Programmatic,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.selected_all.try_get().unwrap_or(true));
}

#[test]
fn rebuild_with_changed_text_returns_changed() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = SelectableLabel::new("first").build(&mut ctx);
    let changed = SelectableLabel::new("second").rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert_eq!(element.text, "second");
}
