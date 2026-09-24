use super::*;
use crate::accessibility::AccessibilityRole;
use crate::component::{AnyElement, EventTimestamp, FocusReason};
use crate::environment::Environment;
use crate::input::{Modifiers, MouseButton, PhysicalKey};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn selection_binding(initial: Option<usize>) -> Binding<Option<usize>> {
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

fn build_list<T: Clone + Send + 'static, V: View, F>(view: List<T, V, F>) -> ListElement
where
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

#[test]
fn external_selection_write_uses_exact_rebuild_edge() {
    let selection = selection_binding(None);
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = List::new(vec!["a".to_string()], |item: &String| {
        TextView::new(item.clone())
    })
    .selection(selection.clone())
    .build(&mut ctx);
    assert_eq!(selection.dependency_edge_count(), 1);
    harness.registry.clear();

    selection.set(Some(0));

    assert!(harness.registry.is_dirty(element.id));
    assert!(harness.registry.is_accessibility_changed(element.id));
}

struct PanicRow;

struct PanicRowElement {
    id: ElementId,
}

impl View for PanicRow {
    type Element = PanicRowElement;

    fn build(&self, _ctx: &mut BuildContext<'_>) -> Self::Element {
        PanicRowElement {
            id: ElementId::new(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext<'_>) -> bool {
        panic!("intentional list row rebuild panic")
    }
}

impl Element for PanicRowElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx<'_>) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

#[test]
fn optional_selection_removal_rolls_back_when_row_rebuild_panics() {
    let selection = selection_binding(None);
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let mut element = List::new(vec![0_u8], |_| PanicRow)
        .selection(selection.clone())
        .build(&mut ctx);
    assert_eq!(selection.dependency_edge_count(), 1);

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        List::new(vec![0_u8], |_| PanicRow).rebuild(&mut element, &mut ctx)
    }));

    assert!(result.is_err());
    assert_eq!(selection.dependency_edge_count(), 1);
    harness.registry.clear();
    selection.set(Some(0));
    assert!(harness.registry.is_dirty(element.id));
}

fn arrow(dir: NamedKey) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(dir),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

fn enter() -> InputEvent {
    arrow(NamedKey::Enter)
}

fn focus_gain() -> InputEvent {
    InputEvent::FocusGained {
        visible: true,
        reason: FocusReason::Programmatic,
        timestamp: EventTimestamp::now(),
    }
}

fn click(x: f32, y: f32) -> InputEvent {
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
fn list_accessibility_role_is_list() {
    let items = vec!["a".to_string(), "b".to_string()];
    let element = build_list(text_list(items).accessibility_label("Symbols"));
    let node = AnyElement::accessibility(&element).expect("a11y node");
    assert_eq!(node.role, AccessibilityRole::List);
    assert_eq!(node.name.as_deref(), Some("Symbols"));
}

#[test]
fn list_is_focusable() {
    let element = build_list(text_list(vec!["a".to_string()]));
    assert!(Focusable::focus_behavior(&element).can_focus());
}

#[test]
fn rows_expose_list_item_role() {
    let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let element = build_list(text_list(items));
    for child in Element::children(&element) {
        let node = child
            .as_element()
            .accessibility()
            .expect("row exposes a11y");
        assert_eq!(node.role, AccessibilityRole::ListItem);
    }
}

#[test]
fn arrow_down_advances_selection() {
    let selection = selection_binding(None);
    let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let mut element = build_list(text_list(items).selection(selection.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &arrow(NamedKey::ArrowDown),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(selection.try_get().flatten(), Some(0));
    crate::component::AnyElement::on_event(
        &mut element,
        &arrow(NamedKey::ArrowDown),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(selection.try_get().flatten(), Some(1));
}

#[test]
fn arrow_up_clamps_at_zero() {
    let selection = selection_binding(Some(0));
    let items = vec!["a".to_string(), "b".to_string()];
    let mut element = build_list(text_list(items).selection(selection.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &arrow(NamedKey::ArrowUp),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(selection.try_get().flatten(), Some(0));
}

#[test]
fn end_jumps_to_last_row() {
    let selection = selection_binding(None);
    let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let mut element = build_list(text_list(items).selection(selection.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &arrow(NamedKey::End),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(selection.try_get().flatten(), Some(2));
}

#[test]
fn home_jumps_to_first_row() {
    let selection = selection_binding(Some(2));
    let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let mut element = build_list(text_list(items).selection(selection.clone()));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &arrow(NamedKey::Home),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(selection.try_get().flatten(), Some(0));
}

#[test]
fn enter_fires_on_activate_with_selected_index() {
    let selection = selection_binding(Some(1));
    let last = Arc::new(AtomicUsize::new(usize::MAX));
    let last_clone = last.clone();
    let items = vec!["a".to_string(), "b".to_string()];
    let mut element = build_list(
        text_list(items)
            .selection(selection)
            .on_activate(move |idx| last_clone.store(idx, Ordering::Relaxed)),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let outcome = crate::component::AnyElement::on_event(
        &mut element,
        &enter(),
        &EventContext::test_default(),
        bounds,
    );
    assert!(outcome.is_handled());
    assert_eq!(last.load(Ordering::Relaxed), 1);
}

#[test]
fn enter_without_selection_is_noop() {
    let selection = selection_binding(None);
    let last = Arc::new(AtomicUsize::new(0));
    let last_clone = last.clone();
    let items = vec!["a".to_string()];
    let mut element = build_list(
        text_list(items)
            .selection(selection)
            .on_activate(move |idx| {
                last_clone.fetch_add(idx + 1, Ordering::Relaxed);
            }),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &enter(),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(last.load(Ordering::Relaxed), 0);
}

#[test]
fn click_on_row_updates_selection() {
    let selection = selection_binding(None);
    let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let env = Environment::new();
    let mut element = {
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        text_list(items)
            .selection(selection.clone())
            .build(&mut build_ctx)
    };
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    // layout-v2: single-pass `layout` measures and positions rows; the old
    // explicit `layout_children` pass is gone. Row bounds are read back via
    // `cached_child_bounds`.
    let _ = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
    let row_bounds = Element::cached_child_bounds(&element)[1];
    let target = Point::new(row_bounds.origin.x + 1.0, row_bounds.origin.y + 1.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &click(target.x, target.y),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(selection.try_get().flatten(), Some(1));
}

#[test]
fn rebuild_with_removed_row_shrinks_children() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let items3 = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let mut element = text_list(items3).build(&mut ctx);
    assert_eq!(Element::children(&element).len(), 3);
    let items2 = vec!["a".to_string(), "b".to_string()];
    let changed = text_list(items2).rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert_eq!(Element::children(&element).len(), 2);
}

#[test]
fn no_selection_binding_means_keyboard_is_inert() {
    let items = vec!["a".to_string(), "b".to_string()];
    let mut element = build_list(text_list(items));
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    crate::component::AnyElement::on_event(
        &mut element,
        &focus_gain(),
        &EventContext::test_default(),
        bounds,
    );
    let outcome = crate::component::AnyElement::on_event(
        &mut element,
        &arrow(NamedKey::ArrowDown),
        &EventContext::test_default(),
        bounds,
    );
    assert!(outcome.is_ignored());
}
