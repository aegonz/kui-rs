use super::*;
use crate::accessibility::AccessibilityRole;
use crate::component::{AnyElement, EventContext, EventTimestamp, FocusReason, InputEvent};
use crate::environment::Environment;
use crate::input::{Key, KeyboardEvent, Modifiers, NamedKey, PhysicalKey};
use crate::interaction::ElementId;
use crate::layout::Rect;
use crate::state::Binding;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn string_binding(initial: &str) -> Binding<String> {
    let h = crate::test_redraw::test_redraw_harness();
    let id = ElementId::new();
    let (signal, _) = crate::state::get_or_init_state(
        &h.storage,
        id,
        crate::state::StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Never,
        || initial.to_string(),
    );
    Binding::new(signal, h.state_ref)
}

fn build_field(view: SearchField) -> TextFieldElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

fn focus_gain(visible: bool) -> InputEvent {
    InputEvent::FocusGained {
        reason: FocusReason::Programmatic,
        visible,
        timestamp: EventTimestamp::now(),
    }
}

fn escape_press() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Escape),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn default_placeholder_is_search() {
    let value = string_binding("");
    let field = build_field(SearchField::new(value));
    let node = AnyElement::accessibility(&field).expect("a11y node");
    assert_eq!(node.role, AccessibilityRole::SearchField);
    assert_eq!(node.name.as_deref(), Some("Search"));
}

#[test]
fn override_placeholder_propagates() {
    let value = string_binding("");
    let field = build_field(SearchField::new(value).placeholder("Filter results"));
    let node = AnyElement::accessibility(&field).expect("a11y node");
    assert_eq!(node.name.as_deref(), Some("Filter results"));
}

#[test]
fn role_is_search_field_even_when_value_present() {
    let value = string_binding("hello");
    let field = build_field(SearchField::new(value));
    let node = AnyElement::accessibility(&field).expect("a11y node");
    assert_eq!(node.role, AccessibilityRole::SearchField);
    assert_eq!(node.value.as_deref(), Some("hello"));
}

#[test]
fn escape_clears_value_by_default() {
    let value = string_binding("query");
    let mut field = build_field(SearchField::new(value.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 32.0);
    crate::component::AnyElement::on_event(
        &mut field,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut field,
        &escape_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(value.try_get().as_deref(), Some(""));
}

#[test]
fn on_clear_fires_when_escape_clears_non_empty_value() {
    let value = string_binding("query");
    let fired = Arc::new(AtomicBool::new(false));
    let fired_clone = fired.clone();
    let mut field = build_field(
        SearchField::new(value.clone())
            .on_clear(move || fired_clone.store(true, Ordering::Relaxed)),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 32.0);
    crate::component::AnyElement::on_event(
        &mut field,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut field,
        &escape_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(fired.load(Ordering::Relaxed));
}

#[test]
fn on_clear_does_not_fire_when_value_already_empty() {
    let value = string_binding("");
    let fired = Arc::new(AtomicBool::new(false));
    let fired_clone = fired.clone();
    let mut field = build_field(
        SearchField::new(value).on_clear(move || fired_clone.store(true, Ordering::Relaxed)),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 32.0);
    crate::component::AnyElement::on_event(
        &mut field,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut field,
        &escape_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(!fired.load(Ordering::Relaxed));
}

#[test]
fn disabled_field_reports_disabled_state() {
    let value = string_binding("");
    let field = build_field(SearchField::new(value).disabled(true));
    let node = AnyElement::accessibility(&field).expect("a11y node");
    assert!(node.state.disabled);
}

#[test]
fn explicit_escape_behavior_overrides_default() {
    let value = string_binding("query");
    let mut field = build_field(
        SearchField::new(value.clone()).escape_behavior(TextFieldEscapeBehavior::Ignore),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 32.0);
    crate::component::AnyElement::on_event(
        &mut field,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut field,
        &escape_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(value.try_get().as_deref(), Some("query"));
}
