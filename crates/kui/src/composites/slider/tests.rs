use super::*;
use crate::accessibility::AccessibilityRole;
use crate::component::{AnyElement, EventTimestamp};
use crate::environment::Environment;
use crate::input::{Modifiers, MouseButton, PhysicalKey};

fn test_binding(initial: f32) -> Binding<f32> {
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

fn build_slider(view: Slider) -> SliderElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

fn build_vslider(view: VerticalSlider) -> SliderElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

#[test]
fn slider_external_value_write_uses_exact_paint_and_accessibility_edge() {
    let value = test_binding(0.0);
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = Slider::new(value.clone()).build(&mut ctx);
    let id = Element::element_id(&element);
    assert_eq!(value.dependency_edge_count(), 1);
    harness.registry.clear();

    value.set(0.5);

    assert!(harness.registry.is_paint_only(id));
    assert!(!harness.registry.is_dirty(id));
    assert!(harness.registry.is_accessibility_changed(id));
}

#[test]
fn stepper_external_value_write_uses_exact_paint_and_accessibility_edge() {
    let value = test_binding(0.0);
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = Stepper::new(value.clone(), SliderRange::new(0.0, 10.0)).build(&mut ctx);
    let id = Element::element_id(&element);
    assert_eq!(value.dependency_edge_count(), 1);
    harness.registry.clear();

    value.set(1.0);

    assert!(harness.registry.is_paint_only(id));
    assert!(!harness.registry.is_dirty(id));
    assert!(harness.registry.is_accessibility_changed(id));
}

/// One-element resolver for [`SessionCtx::holder_mut`] in unit tests
/// that drive a [`SliderDragHandler`] without standing up a container.
struct LocalSliderResolver<'a> {
    element: &'a mut SliderElement,
    bounds: Rect,
}

impl crate::interaction::HolderResolver for LocalSliderResolver<'_> {
    fn resolve_holder(&mut self, _id: ElementId) -> Option<crate::interaction::HolderRef<'_>> {
        Some(crate::interaction::HolderRef {
            element: self.element as &mut dyn std::any::Any,
            bounds: self.bounds,
        })
    }
}

/// Carries a session accepted by an explicit per-test request scope so unit
/// tests can drive its move/end callbacks without a dispatcher.
struct TestSliderDrag {
    session: crate::interaction::PointerSession,
}

impl TestSliderDrag {
    fn begin(
        element: &mut SliderElement,
        event: &InputEvent,
        bounds: Rect,
    ) -> (crate::component::EventOutcome, Self) {
        let id = Element::element_id(element);
        let mut requests = crate::interaction::SessionRequestTestHarness::election();
        let event_ctx = requests.context(crate::component::EventPhase::Target, id, Some(id));
        let outcome = crate::component::AnyElement::on_event(element, event, &event_ctx, bounds);
        let mut sessions = requests.drain();
        assert_eq!(sessions.len(), 1, "press must submit exactly one session");
        let session = sessions.pop().expect("checked one session");
        (outcome, Self { session })
    }

    fn move_to(&mut self, element: &mut SliderElement, bounds: Rect, cursor: Point) {
        let holder = self.session.holder;
        let mut resolver = LocalSliderResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(cursor, holder).with_resolver(&mut resolver);
        self.session.handler.on_move(&mut ctx);
    }

    fn end(
        mut self,
        element: &mut SliderElement,
        bounds: Rect,
        reason: crate::interaction::SessionEndReason,
    ) {
        let holder = self.session.holder;
        let mut resolver = LocalSliderResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(Point::ZERO, holder).with_resolver(&mut resolver);
        self.session.handler.on_end(&mut ctx, reason);
    }
}

fn build_stepper(view: Stepper) -> StepperElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

fn click(x: f32, y: f32, pressed: bool) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        x,
        y,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn key(named: NamedKey) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(named),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: None,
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

// ---------------------------------------------------------------------------
// SliderRange unit tests
// ---------------------------------------------------------------------------

#[test]
fn range_clamps_into_bounds() {
    let r = SliderRange::new(0.0, 10.0);
    assert_eq!(r.clamp(-3.0), 0.0);
    assert_eq!(r.clamp(15.0), 10.0);
    assert_eq!(r.clamp(5.5), 5.5);
}

#[test]
fn range_clamps_nan_to_min() {
    let r = SliderRange::new(0.0, 10.0);
    assert_eq!(r.clamp(f32::NAN), 0.0);
}

#[test]
fn stepped_range_quantizes_value_to_step_boundary() {
    let r = SliderRange::stepped(0.0, 10.0, 2.5);
    assert!((r.quantize(3.7) - 2.5).abs() < f32::EPSILON);
    assert!((r.quantize(8.3) - 7.5).abs() < f32::EPSILON);
    // Edge: clamp first, then quantize.
    assert!((r.quantize(15.0) - 10.0).abs() < f32::EPSILON);
}

#[test]
fn negative_or_zero_step_falls_back_to_continuous() {
    let r = SliderRange::stepped(0.0, 10.0, -1.0);
    assert!(r.step.is_none());
    let r = SliderRange::stepped(0.0, 10.0, 0.0);
    assert!(r.step.is_none());
}

#[test]
fn keyboard_step_defaults_to_one_percent_for_continuous() {
    let r = SliderRange::new(0.0, 100.0);
    assert!((r.keyboard_step() - 1.0).abs() < 1e-6);
}

#[test]
fn page_step_is_ten_times_keyboard_step() {
    let r = SliderRange::stepped(0.0, 10.0, 0.5);
    assert!((r.page_step() - 5.0).abs() < f32::EPSILON);
}

#[test]
fn fraction_zero_for_zero_extent_range() {
    let r = SliderRange::new(5.0, 5.0);
    assert_eq!(r.fraction(5.0), 0.0);
}

// ---------------------------------------------------------------------------
// Slider tests
// ---------------------------------------------------------------------------

#[test]
fn slider_value_reflects_binding_clamped_to_range() {
    let binding = test_binding(0.5);
    let view = Slider::new(binding.clone()).range(SliderRange::new(0.0, 1.0));
    let element = build_slider(view);
    assert!((element.value() - 0.5).abs() < f32::EPSILON);

    binding.set(2.0);
    let element = build_slider(Slider::new(binding).range(SliderRange::new(0.0, 1.0)));
    assert_eq!(element.value(), 1.0);
}

#[test]
fn slider_layout_fills_width_and_uses_thumb_height() {
    let mut element = build_slider(Slider::new(test_binding(0.5)));
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        crate::layout::BoxConstraints::loose(Size::new(220.0, 60.0)),
        &mut ctx,
    );
    assert_eq!(size.width, 220.0);
    assert_eq!(size.height, SliderStyle::default().thumb_diameter);
}

#[test]
fn click_in_track_writes_proportional_value() {
    let binding = test_binding(0.0);
    let mut element = build_slider(Slider::new(binding.clone()).range(SliderRange::new(0.0, 1.0)));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 14.0);
    let half = SliderStyle::default().thumb_diameter * 0.5; // 7
    // Center of usable track. Usable width = 100 - 2*7 = 86. Center x = 7+43=50.
    let (_, session) = TestSliderDrag::begin(&mut element, &click(50.0, 7.0, true), bounds);
    let v = binding.try_get().unwrap();
    assert!(
        (v - 0.5).abs() < 0.01,
        "expected ~0.5 for track center, got {v}"
    );
    // Press submits one scoped session; finish its isolated lifecycle.
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::PointerUp,
    );
    let _ = half;
}

#[test]
fn drag_updates_value_continuously() {
    let binding = test_binding(0.0);
    let mut element = build_slider(Slider::new(binding.clone()).range(SliderRange::new(0.0, 1.0)));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 14.0);
    let (_, mut session) = TestSliderDrag::begin(&mut element, &click(7.0, 7.0, true), bounds); // grab at left
    assert_eq!(binding.try_get(), Some(0.0));
    // Drag to the right edge through the session handler — MouseMoved
    // events are no longer dispatched to the element while a session is
    // active.
    session.move_to(&mut element, bounds, Point::new(93.0, 7.0));
    let v = binding.try_get().unwrap();
    assert!((v - 1.0).abs() < 1e-3, "expected ~1.0, got {v}");
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::PointerUp,
    );
    assert!(!element.is_dragging(), "session end clears dragging");
}

#[test]
fn keyboard_arrow_increments_by_step() {
    let binding = test_binding(0.5);
    let mut element =
        build_slider(Slider::new(binding.clone()).range(SliderRange::stepped(0.0, 1.0, 0.1)));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 14.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::ArrowRight),
        &EventContext::test_default(),
        bounds,
    );
    let v = binding.try_get().unwrap();
    assert!((v - 0.6).abs() < 1e-4, "expected 0.6, got {v}");
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::ArrowLeft),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::ArrowLeft),
        &EventContext::test_default(),
        bounds,
    );
    let v = binding.try_get().unwrap();
    assert!((v - 0.4).abs() < 1e-4, "expected 0.4, got {v}");
}

#[test]
fn keyboard_page_keys_use_ten_times_step() {
    let binding = test_binding(5.0);
    let mut element =
        build_slider(Slider::new(binding.clone()).range(SliderRange::stepped(0.0, 100.0, 0.5)));
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 14.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::PageUp),
        &EventContext::test_default(),
        bounds,
    );
    let v = binding.try_get().unwrap();
    assert!((v - 10.0).abs() < 1e-4, "expected 10.0, got {v}");
}

#[test]
fn keyboard_home_jumps_to_min_end_to_max() {
    let binding = test_binding(50.0);
    let mut element =
        build_slider(Slider::new(binding.clone()).range(SliderRange::new(0.0, 100.0)));
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 14.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::Home),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(0.0));
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::End),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(100.0));
}

#[test]
fn disabled_slider_ignores_keyboard_and_clicks() {
    let binding = test_binding(0.5);
    let mut element = build_slider(
        Slider::new(binding.clone())
            .range(SliderRange::new(0.0, 1.0))
            .disabled(true),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 14.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::ArrowRight),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click(50.0, 7.0, true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click(50.0, 7.0, false),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(0.5));
}

#[test]
fn slider_accessibility_role_and_value() {
    let binding = test_binding(0.42);
    let element = build_slider(
        Slider::new(binding)
            .range(SliderRange::new(0.0, 1.0))
            .accessibility_label("Volume"),
    );
    let node = AnyElement::accessibility(&element).unwrap();
    assert_eq!(node.role, AccessibilityRole::Slider);
    assert_eq!(node.name.as_deref(), Some("Volume"));
    assert!(node.value.as_deref().unwrap().contains("0.420"));
}

// ---------------------------------------------------------------------------
// VerticalSlider tests
// ---------------------------------------------------------------------------

#[test]
fn vertical_slider_layout_fills_height_and_uses_thumb_width() {
    let mut element = build_vslider(VerticalSlider::new(test_binding(0.5)));
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        crate::layout::BoxConstraints::loose(Size::new(60.0, 220.0)),
        &mut ctx,
    );
    assert_eq!(size.height, 220.0);
    assert_eq!(size.width, SliderStyle::default().thumb_diameter);
}

#[test]
fn vertical_slider_top_is_max_value() {
    let binding = test_binding(0.0);
    let mut element =
        build_vslider(VerticalSlider::new(binding.clone()).range(SliderRange::new(0.0, 1.0)));
    // Layout sized 14 wide (thumb), 100 tall.
    let bounds = Rect::from_xywh(0.0, 0.0, 14.0, 100.0);
    let (_, session) = TestSliderDrag::begin(&mut element, &click(7.0, 7.0, true), bounds); // top → max
    let v = binding.try_get().unwrap();
    assert!((v - 1.0).abs() < 1e-3, "expected ~1.0 at top, got {v}");
    session.end(
        &mut element,
        bounds,
        crate::interaction::SessionEndReason::PointerUp,
    );
}

// ---------------------------------------------------------------------------
// Stepper tests
// ---------------------------------------------------------------------------

#[test]
fn stepper_default_step_is_one_when_range_continuous() {
    let view = Stepper::new(test_binding(0.0), SliderRange::new(0.0, 5.0));
    let element = build_stepper(view);
    assert_eq!(element.range.step, Some(1.0));
}

#[test]
fn stepper_increment_clamps_to_max() {
    let binding = test_binding(4.0);
    let mut element = build_stepper(Stepper::new(binding.clone(), SliderRange::new(0.0, 5.0)));
    element.increment();
    assert_eq!(binding.try_get(), Some(5.0));
    element.increment(); // already at max
    assert_eq!(binding.try_get(), Some(5.0));
}

#[test]
fn stepper_decrement_clamps_to_min() {
    let binding = test_binding(1.0);
    let mut element = build_stepper(Stepper::new(binding.clone(), SliderRange::new(0.0, 5.0)));
    element.decrement();
    assert_eq!(binding.try_get(), Some(0.0));
    element.decrement(); // already at min
    assert_eq!(binding.try_get(), Some(0.0));
}

#[test]
fn stepper_click_minus_decrements_click_plus_increments() {
    let binding = test_binding(3.0);
    let mut element = build_stepper(Stepper::new(binding.clone(), SliderRange::new(0.0, 10.0)));
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        crate::layout::BoxConstraints::loose(Size::new(120.0, 24.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);

    // Minus button is the first 24 pt.
    crate::component::AnyElement::on_event(
        &mut element,
        &click(12.0, 12.0, true),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(2.0));
    // Plus button is the last 24 pt.
    let plus_x = size.width - 12.0;
    crate::component::AnyElement::on_event(
        &mut element,
        &click(plus_x, 12.0, true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &click(plus_x, 12.0, true),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(4.0));
}

#[test]
fn stepper_keyboard_arrows_change_value() {
    let binding = test_binding(2.0);
    let mut element = build_stepper(Stepper::new(binding.clone(), SliderRange::new(0.0, 10.0)));
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        crate::layout::BoxConstraints::loose(Size::new(120.0, 24.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(true),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::ArrowUp),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(3.0));
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::ArrowDown),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &key(NamedKey::ArrowDown),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(1.0));
}

#[test]
fn stepper_disabled_ignores_clicks() {
    let binding = test_binding(2.0);
    let mut element =
        build_stepper(Stepper::new(binding.clone(), SliderRange::new(0.0, 10.0)).disabled(true));
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        crate::layout::BoxConstraints::loose(Size::new(120.0, 24.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
    crate::component::AnyElement::on_event(
        &mut element,
        &click(12.0, 12.0, true),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(binding.try_get(), Some(2.0));
}

#[test]
fn stepper_accessibility_role_and_value() {
    let binding = test_binding(7.0);
    let element = build_stepper(
        Stepper::new(binding, SliderRange::new(0.0, 10.0)).accessibility_label("Quantity"),
    );
    let node = AnyElement::accessibility(&element).unwrap();
    assert_eq!(node.role, AccessibilityRole::Slider);
    assert_eq!(node.value.as_deref(), Some("7"));
    assert_eq!(node.name.as_deref(), Some("Quantity"));
}

// The stepper paints its zone hovers from element state. Its focus cell guards
// keyboard stepping and feeds the accessibility node, and nothing reads its
// focus visibility: the stepper draws no focus ring.
#[test]
fn stepper_focus_writes_mark_rebuild_and_hover_writes_mark_paint() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let ctx = harness.build_context(&env);
    let id = ElementId::new();
    let (hovered_minus, hovered_plus, focused, focus_visible) =
        super::helpers::create_stepper_bindings(&ctx, id);
    let _ = harness.registry.drain_all();

    for (cell, name) in [(focused, "focus"), (focus_visible, "focus visibility")] {
        cell.set(true);
        let (rebuild, paint) = harness.registry.drain_all();
        assert!(rebuild.contains(&id), "{name}");
        assert!(!paint.contains(&id), "nothing paints from {name}");
    }

    for (cell, name) in [(hovered_minus, "minus hover"), (hovered_plus, "plus hover")] {
        cell.set(true);
        let (rebuild, paint) = harness.registry.drain_all();
        assert!(rebuild.contains(&id), "{name}");
        assert!(paint.contains(&id), "{name}");
    }
}
