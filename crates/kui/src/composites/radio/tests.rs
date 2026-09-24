use super::*;
use crate::accessibility::AccessibilityRole;
use crate::component::{AnyElement, EventTimestamp, LayoutCtx};
use crate::environment::Environment;
use crate::input::{Modifiers, MouseButton, PhysicalKey};
use crate::layout::LayoutOwner;
use crate::view_host::{ViewContainer, ViewFactory};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Choice {
    Cash,
    Crypto,
    Bonds,
}

fn test_binding<T: Clone + Send + Sync + 'static>(initial: T) -> Binding<T> {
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

fn build_radio<T>(view: RadioButton<T>) -> RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

#[test]
fn external_selection_write_uses_exact_paint_and_accessibility_edge() {
    let selection = test_binding(Choice::Cash);
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = RadioButton::new(selection.clone(), Choice::Crypto).build(&mut ctx);
    assert_eq!(selection.dependency_edge_count(), 1);
    harness.registry.clear();

    selection.set(Choice::Crypto);

    assert!(harness.registry.is_paint_only(element.id));
    assert!(!harness.registry.is_dirty(element.id));
    assert!(harness.registry.is_accessibility_changed(element.id));
}

struct LocalRadioResolver<'a, T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    element: &'a mut RadioButtonElement<T>,
    bounds: Rect,
}

impl<T> crate::interaction::HolderResolver for LocalRadioResolver<'_, T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn resolve_holder(&mut self, _id: ElementId) -> Option<crate::interaction::HolderRef<'_>> {
        Some(crate::interaction::HolderRef {
            element: self.element as &mut dyn std::any::Any,
            bounds: self.bounds,
        })
    }
}

struct TestRadioPress {
    session: crate::interaction::PointerSession,
}

impl TestRadioPress {
    fn begin<T>(
        element: &mut RadioButtonElement<T>,
        event: &InputEvent,
        bounds: Rect,
    ) -> (EventOutcome, Self)
    where
        T: Clone + PartialEq + Send + Sync + 'static,
    {
        let id = Element::element_id(element);
        let mut requests = crate::interaction::SessionRequestTestHarness::election();
        let event_ctx = requests.context(crate::component::EventPhase::Target, id, Some(id));
        let outcome = crate::component::AnyElement::on_event(element, event, &event_ctx, bounds);
        let mut sessions = requests.drain();
        assert_eq!(sessions.len(), 1, "press must submit exactly one session");
        let session = sessions.pop().expect("checked one session");
        (outcome, Self { session })
    }

    fn end<T>(
        mut self,
        element: &mut RadioButtonElement<T>,
        bounds: Rect,
        cursor: Point,
        reason: crate::interaction::SessionEndReason,
    ) where
        T: Clone + PartialEq + Send + Sync + 'static,
    {
        let holder = self.session.holder;
        let mut resolver = LocalRadioResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(cursor, holder).with_resolver(&mut resolver);
        self.session.handler.on_end(&mut ctx, reason);
    }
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
        reason: crate::component::FocusReason::Programmatic,
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn radio_is_selected_when_binding_matches_value() {
    let selection = test_binding(Choice::Crypto);
    let element = build_radio(RadioButton::new(selection.clone(), Choice::Crypto));
    assert!(element.is_selected());
    let element = build_radio(RadioButton::new(selection, Choice::Cash));
    assert!(!element.is_selected());
}

#[test]
fn click_inside_bounds_selects_radio_and_writes_binding() {
    let selection = test_binding(Choice::Cash);
    let mut element = build_radio(RadioButton::new(selection.clone(), Choice::Crypto));
    let bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    let (_, session) = TestRadioPress::begin(&mut element, &click_at(8.0, 8.0, true), bounds);
    session.end(
        &mut element,
        bounds,
        Point::new(8.0, 8.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(element.is_selected());
    assert_eq!(selection.try_get(), Some(Choice::Crypto));
}

#[test]
fn click_release_outside_bounds_does_not_select() {
    let selection = test_binding(Choice::Cash);
    let mut element = build_radio(RadioButton::new(selection.clone(), Choice::Crypto));
    let bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    let (_, session) = TestRadioPress::begin(&mut element, &click_at(8.0, 8.0, true), bounds);
    // End session with cursor far outside.
    session.end(
        &mut element,
        bounds,
        Point::new(100.0, 100.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_selected());
    assert_eq!(selection.try_get(), Some(Choice::Cash));
}

#[test]
fn space_when_focused_selects_radio() {
    let selection = test_binding(Choice::Cash);
    let mut element = build_radio(RadioButton::new(selection.clone(), Choice::Bonds));
    let bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    let outcome = crate::component::AnyElement::on_event(
        &mut element,
        &space_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(outcome.is_handled());
    assert!(element.is_selected());
    assert_eq!(selection.try_get(), Some(Choice::Bonds));
}

#[test]
fn space_without_focus_is_ignored() {
    let selection = test_binding(Choice::Cash);
    let mut element = build_radio(RadioButton::new(selection.clone(), Choice::Bonds));
    let bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    let outcome = crate::component::AnyElement::on_event(
        &mut element,
        &space_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(outcome.is_ignored());
    assert!(!element.is_selected());
}

#[test]
fn space_when_disabled_is_ignored() {
    let selection = test_binding(Choice::Cash);
    let mut element =
        build_radio(RadioButton::new(selection.clone(), Choice::Bonds).disabled(true));
    let bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    let outcome = crate::component::AnyElement::on_event(
        &mut element,
        &space_press(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(outcome.is_ignored());
}

#[test]
fn click_when_disabled_does_not_select() {
    let selection = test_binding(Choice::Cash);
    let mut element =
        build_radio(RadioButton::new(selection.clone(), Choice::Bonds).disabled(true));
    let bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(8.0, 8.0, true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click_at(8.0, 8.0, false),
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_selected());
}

#[test]
fn on_select_callback_fires_on_selection_only_once_per_change() {
    let selection = test_binding(Choice::Cash);
    let counter = Arc::new(AtomicBool::new(false));
    let counter_clone = counter.clone();
    let mut element = build_radio(
        RadioButton::new(selection.clone(), Choice::Crypto)
            .on_select(move |_| counter_clone.store(true, Ordering::Relaxed)),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    let (_, session) = TestRadioPress::begin(&mut element, &click_at(8.0, 8.0, true), bounds);
    session.end(
        &mut element,
        bounds,
        Point::new(8.0, 8.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(counter.load(Ordering::Relaxed));

    // Selecting the already-selected radio is a no-op for the callback.
    counter.store(false, Ordering::Relaxed);
    let (_, session) = TestRadioPress::begin(&mut element, &click_at(8.0, 8.0, true), bounds);
    session.end(
        &mut element,
        bounds,
        Point::new(8.0, 8.0),
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(
        !counter.load(Ordering::Relaxed),
        "callback must not fire when value already matches"
    );
}

#[test]
fn focus_behavior_is_disabled_when_disabled() {
    let selection = test_binding(Choice::Cash);
    let element = build_radio(RadioButton::new(selection.clone(), Choice::Crypto).disabled(true));
    assert!(!Focusable::focus_behavior(&element).can_focus());
}

#[test]
fn accessibility_node_has_radio_role_and_selected_state() {
    let selection = test_binding(Choice::Crypto);
    let element = build_radio(
        RadioButton::new(selection.clone(), Choice::Crypto)
            .accessibility_label("Crypto allocation"),
    );
    let node = AnyElement::accessibility(&element).expect("Radio exposes accessibility");
    assert_eq!(node.role, AccessibilityRole::Radio);
    assert!(node.state.selected);
    assert_eq!(node.state.toggled, Some(true));
    assert_eq!(node.name.as_deref(), Some("Crypto allocation"));
}

#[test]
fn accessibility_node_unselected_state() {
    let selection = test_binding(Choice::Cash);
    let element = build_radio(RadioButton::new(selection, Choice::Crypto));
    let node = AnyElement::accessibility(&element).unwrap();
    assert!(!node.state.selected);
    assert_eq!(node.state.toggled, Some(false));
}

#[test]
fn radio_group_layout_returns_vstack_size() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let selection = test_binding(Choice::Cash);
    let group = RadioGroup::new((
        RadioButton::new(selection.clone(), Choice::Cash),
        RadioButton::new(selection.clone(), Choice::Crypto),
        RadioButton::new(selection, Choice::Bonds),
    ))
    .spacing(4.0);
    let mut element = group.build(&mut build_ctx);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    // Three 16-pt radios + two 4-pt gaps.
    assert!((size.height - (16.0 * 3.0 + 4.0 * 2.0)).abs() < 0.01);
    assert_eq!(size.width, 16.0); // VStack width = max child width
}

#[test]
fn radio_group_accessibility_role_is_radio_group() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let selection = test_binding(Choice::Cash);
    let group = RadioGroup::new((RadioButton::new(selection, Choice::Cash),))
        .accessibility_label("Allocation");
    let element = group.build(&mut build_ctx);
    let node = AnyElement::accessibility(&element).expect("RadioGroup exposes accessibility");
    assert_eq!(node.role, AccessibilityRole::RadioGroup);
    assert_eq!(node.name.as_deref(), Some("Allocation"));
}

#[test]
fn radio_group_children_receive_host_routed_events() {
    let selection = test_binding(Choice::Cash);
    let selection_view = selection.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(RadioGroup::new((
            RadioButton::new(selection_view.clone(), Choice::Cash),
            RadioButton::new(selection_view.clone(), Choice::Crypto),
        )))
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel(1);
    let mut container = ViewContainer::new(view_factory, runtime.handle().clone(), redraw_tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();

    // Click on the second radio (Crypto). RadioGroup default spacing is 8.
    // The single-pass VStack content-hugs its cross axis: it
    // reports the width of its widest child (16px) and centers each child
    // within that hugged box, so the radios sit at local x ∈ [0, 16].
    // The main-axis layout is unchanged: first radio y ∈ [0, 16], second at
    // y ∈ [24, 40] after the 8-pt gap. Click at x=8 to land inside the second
    // radio's hugged horizontal extent.
    let click_x = 8.0;
    let click_y = 32.0;
    let root = container.reconciler().root().expect("overlay host");
    let group = root.children().first().expect("user root");
    let group = group
        .as_any()
        .downcast_ref::<RadioGroupElement>()
        .expect("user root must be the radio group");
    assert!(
        Element::as_event_handler(group).is_none(),
        "RadioGroup must remain a structural wrapper; parent-side forwarding rebinds child session provenance",
    );
    let crypto_id = Element::children(group)[1].element_id();

    let press = container.handle_input_outcome(click_at(click_x, click_y, true));
    assert!(press.is_handled());
    let session = container
        .interaction_state()
        .current_session()
        .expect("host-routed child press must promote a pointer session");
    assert_eq!(session.holder, crypto_id);
    assert_eq!(session.layout_source(), crypto_id);

    let release = container.handle_input_outcome(click_at(click_x, click_y, false));
    assert!(release.is_handled());
    assert!(!container.interaction_state().has_session());

    assert_eq!(selection.try_get(), Some(Choice::Crypto));
}

#[test]
fn rebuild_radio_with_changed_value_returns_changed() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let selection = test_binding(Choice::Cash);
    let mut element = RadioButton::new(selection.clone(), Choice::Cash).build(&mut ctx);
    let changed = RadioButton::new(selection, Choice::Crypto).rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert_eq!(element.value, Choice::Crypto);
}
