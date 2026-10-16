//! Hover + layout-sizing + on_change tests.

use super::support::*;

#[test]
fn mouse_entered_marks_text_field_hovered() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("hi")).build(&mut ctx);

    assert!(!element.is_hovered());

    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 34.0);
    element.on_event(
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    assert!(element.is_hovered());
}

#[test]
fn mouse_left_clears_text_field_hover() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("hi")).build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 34.0);

    element.on_event(
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(element.is_hovered());

    element.on_event(
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(!element.is_hovered());
}

#[test]
fn disabled_text_field_does_not_react_to_hover_events() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("hi"))
        .disabled(true)
        .build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 34.0);

    let result = element.on_event(
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    assert_eq!(result, EventOutcome::ignored());
    assert!(!element.is_hovered());
}

#[test]
fn render_uses_hover_border_when_hovered_but_not_focused() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = TextFieldStyle {
        border: Stroke::new(Color::rgb(0x10, 0x10, 0x10), 1.0),
        border_hovered: Stroke::new(Color::rgb(0x80, 0x80, 0x80), 1.0),
        border_focused: Stroke::new(Color::rgb(0xff, 0x00, 0x00), 1.0),
        border_error: Stroke::new(Color::rgb(0x00, 0xff, 0x00), 1.0),
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(test_binding("hello"))
        .style(style.clone())
        .build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::tight(Size::new(200.0, 34.0)),
        &mut layout_ctx,
    );
    element.on_event(
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, size.width, size.height),
    );

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);

    let strokes = collect_rect_strokes(render_ctx.primitives());
    assert!(
        strokes
            .iter()
            .any(|s| s.color == style.border_hovered.color),
        "hover stroke must appear when field is hovered: got {strokes:?}",
    );
    assert!(
        !strokes.iter().any(|s| s.color == style.border.color),
        "resting stroke must be replaced while hovered",
    );
}

#[test]
fn focus_overrides_hover_in_border_priority() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = TextFieldStyle {
        border: Stroke::new(Color::rgb(0x10, 0x10, 0x10), 1.0),
        border_hovered: Stroke::new(Color::rgb(0x80, 0x80, 0x80), 1.0),
        border_focused: Stroke::new(Color::rgb(0xff, 0x00, 0x00), 1.0),
        border_error: Stroke::new(Color::rgb(0x00, 0xff, 0x00), 1.0),
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(test_binding("hello"))
        .style(style.clone())
        .build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::tight(Size::new(200.0, 34.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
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
        &InputEvent::FocusGained {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);

    let strokes = collect_rect_strokes(render_ctx.primitives());
    assert!(
        strokes
            .iter()
            .any(|s| s.color == style.border_focused.color),
        "focus must win over hover: got {strokes:?}",
    );
    assert!(
        !strokes
            .iter()
            .any(|s| s.color == style.border_hovered.color),
        "hover stroke must not render when focused",
    );
}

#[test]
fn error_overrides_hover_and_focus_in_border_priority() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let style = TextFieldStyle {
        border: Stroke::new(Color::rgb(0x10, 0x10, 0x10), 1.0),
        border_hovered: Stroke::new(Color::rgb(0x80, 0x80, 0x80), 1.0),
        border_focused: Stroke::new(Color::rgb(0xff, 0x00, 0x00), 1.0),
        border_error: Stroke::new(Color::rgb(0x00, 0xff, 0x00), 1.0),
        ..TextFieldStyle::default()
    };
    let mut element = TextField::new(test_binding("hello"))
        .error(true)
        .style(style.clone())
        .build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::tight(Size::new(200.0, 34.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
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
        &InputEvent::FocusGained {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    let mut render_ctx = RenderContext::new();
    element.render(&mut render_ctx, size);

    let strokes = collect_rect_strokes(render_ctx.primitives());
    assert!(
        strokes.iter().any(|s| s.color == style.border_error.color),
        "error must win over both focus and hover: got {strokes:?}",
    );
}

// NOTE: cursor pipeline is exercised end-to-end (MouseMoved → ViewContainer →
// resolve_cursor → InteractionState::cursor()) in
// `crates/kui/src/view_host/container/tests.rs::cursor_pipeline`. Element-level
// `cursor_style_at` tests would be misleading: they pass even when the host
// container never queries the element, which was the original bug.

#[test]
fn text_field_height_does_not_stretch_to_exact_parent_constraint() {
    // Phase 2 contract: parent `Exact(_, 200)` must NOT make a 34-tall
    // text field grow to 200. Width still fills (TextField is variable-
    // width by design), but height stays intrinsic.
    let mut env = Environment::new();
    env.insert(TextMeasurer::new());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = TextField::new(test_binding("hi")).build(&mut build_ctx);

    let size = element.layout(
        BoxConstraints::tight(Size::new(280.0, 200.0)),
        &mut layout_ctx,
    );

    assert!(
        (size.width - 280.0).abs() < f32::EPSILON,
        "TextField width should fill the proposed extent, got {}",
        size.width
    );
    assert!(
        size.height < 200.0,
        "TextField height must not stretch to parent's Exact(_, 200), got {}",
        size.height
    );
}

fn collect_rect_strokes(primitives: &[Primitive]) -> Vec<Stroke> {
    let mut strokes = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Rect(rect) => {
                if let Some(stroke) = rect.stroke {
                    strokes.push(stroke);
                }
            }
            Primitive::Group(group) => strokes.extend(collect_rect_strokes(&group.primitives)),
            _ => {}
        }
    }
    strokes
}

#[test]
fn on_change_fires_on_keystroke() {
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = captured.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding(""))
        .on_change(move |v| captured_clone.lock().push(v.to_string()))
        .build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(captured.lock().clone(), vec!["a".to_string()]);
}

#[test]
fn on_change_fires_on_clear() {
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = captured.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("abc"))
        .escape_behavior(TextFieldEscapeBehavior::Clear)
        .on_change(move |v| captured_clone.lock().push(v.to_string()))
        .build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Named(NamedKey::Escape), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert_eq!(captured.lock().clone(), vec![String::new()]);
}

#[test]
fn on_change_does_not_fire_on_pure_submit() {
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = captured.clone();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(test_binding("abc"))
        .on_change(move |v| captured_clone.lock().push(v.to_string()))
        .build(&mut ctx);
    focus(&element);

    element.on_event(
        &key_event(Key::Named(NamedKey::Enter), None),
        &EventContext::test_default(),
        Rect::from_xywh(0.0, 0.0, 100.0, 40.0),
    );

    assert!(captured.lock().is_empty());
}

#[test]
fn on_change_does_not_fire_on_programmatic_set() {
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = captured.clone();
    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let _element = TextField::new(binding.clone())
        .on_change(move |v| captured_clone.lock().push(v.to_string()))
        .build(&mut ctx);

    binding.set("programmatic".to_string());

    assert!(captured.lock().is_empty());
}

fn mounted_field(element: &dyn crate::component::AnyElement) -> Option<&TextFieldElement> {
    element.as_any().downcast_ref().or_else(|| {
        element
            .children()
            .iter()
            .find_map(|child| mounted_field(child.as_ref()))
    })
}

/// The field subscribes to its value so that a write from anywhere rebuilds
/// it and measures it again: its size and its caret offsets follow the text.
#[test]
fn a_write_to_the_value_from_outside_rebuilds_the_field_and_measures_it_again() {
    use crate::view_host::{ViewContainer, ViewFactory};

    let value = test_binding("");
    let described = value.clone();
    let factory: ViewFactory =
        Box::new(move || Box::new(crate::HStack::new((TextField::new(described),))));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut container = ViewContainer::new(
        factory,
        runtime.handle().clone(),
        crate::app::wake::WakeSlot::new(),
    );
    container.resize(Size::new(300.0, 100.0));
    container.rebuild();
    container.layout();
    let field = mounted_field(container.reconciler().root().unwrap()).unwrap();
    assert_eq!(field.caret_offsets.len(), 1);
    let full = container.full_relayout_passes();

    value.set("abc".to_string());
    container.rebuild();
    container.layout();

    let root = container.reconciler().root().unwrap();
    let field = mounted_field(root).unwrap();
    assert_eq!(field.last_value, "abc", "the write rebuilds the field");
    assert_eq!(field.caret_offsets.len(), 4, "the field is measured again");
    assert!(!root.any_dirty(), "the rebuild leaves the tree clean");
    assert_eq!(
        container.full_relayout_passes(),
        full,
        "a value is content: only the path to the field is laid out"
    );
}

fn paints_text(primitives: &[Primitive], expected: &str) -> bool {
    primitives.iter().any(|primitive| match primitive {
        Primitive::Text(text) => &*text.content == expected,
        Primitive::Group(group) => paints_text(&group.primitives, expected),
        _ => false,
    })
}

/// A capture taken before a write to the value does not show the value. The
/// write marks the field, and with it every boundary above the field.
#[test]
fn a_write_to_the_value_from_outside_is_painted_inside_a_repaint_boundary() {
    use crate::composites::RepaintBoundary;
    use crate::view_host::{ViewContainer, ViewFactory};

    let value = test_binding("before");
    let described = value.clone();
    let factory: ViewFactory = Box::new(move || {
        Box::new(RepaintBoundary::new(crate::HStack::new((TextField::new(
            described,
        ),))))
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut container = ViewContainer::new(
        factory,
        runtime.handle().clone(),
        crate::app::wake::WakeSlot::new(),
    );
    container.resize(Size::new(300.0, 100.0));
    container.rebuild();
    container.layout();
    let capture = {
        let recorded = container.render_recorded();
        assert!(paints_text(recorded.primitives(), "before"));
        recorded.boundary_slices()[0].capture_id
    };

    value.set("after".to_string());
    container.rebuild();
    container.layout();

    let recorded = container.render_recorded();
    assert!(
        paints_text(recorded.primitives(), "after"),
        "the frame after the write shows the written value"
    );
    assert_ne!(recorded.boundary_slices()[0].capture_id, capture);
}

/// A keystroke asks for layout through its own event outcome, and that
/// layout measures the field. The reconcile its write wakes has nothing left
/// to report. An edit that asks for no layout is reported by the reconcile,
/// which is then the only thing that measures the field again.
#[test]
fn an_edit_that_asked_for_layout_is_not_reported_again_by_the_reconcile() {
    use crate::accessibility::AccessibilityActionRequest;
    use crate::component::traits::Accessible;

    let binding = test_binding("");
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = TextField::new(binding.clone()).build(&mut ctx);
    focus(&element);
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);
    let mut reported =
        |element: &mut TextFieldElement| TextField::new(binding.clone()).rebuild(element, &mut ctx);

    let typed = element.on_event(
        &key_event(Key::Character('a'), Some("a")),
        &EventContext::test_default(),
        bounds,
    );
    assert!(typed.needs_layout());
    assert!(!reported(&mut element), "a keystroke is not reported again");

    let committed = element.on_event(&ime_commit("b"), &EventContext::test_default(), bounds);
    assert!(committed.needs_layout());
    assert!(
        !reported(&mut element),
        "an IME commit is not reported again"
    );

    binding.set("written from outside".to_string());
    assert!(reported(&mut element), "a write from outside is reported");

    let dictated = element
        .perform_accessibility_action(&AccessibilityActionRequest::SetValue("said".to_string()));
    assert_eq!(binding.unwrap_get(), "said");
    assert!(!dictated.needs_layout());
    assert!(
        reported(&mut element),
        "an edit that asked for no layout is reported"
    );
}

/// A keystroke the reconcile does not report is still measured and painted:
/// the layout its own event asked for measures the field, and the boundary
/// above the field takes a new capture.
#[test]
fn a_typed_keystroke_is_measured_and_painted_inside_a_repaint_boundary() {
    use crate::composites::RepaintBoundary;
    use crate::view_host::{ViewContainer, ViewFactory};

    let value = test_binding("");
    let described = value.clone();
    let focus = FocusState::new();
    let described_focus = focus.clone();
    let factory: ViewFactory = Box::new(move || {
        Box::new(RepaintBoundary::new(crate::HStack::new((TextField::new(
            described.clone(),
        )
        .focus_state(described_focus.clone()),))))
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut container = ViewContainer::new(
        factory,
        runtime.handle().clone(),
        crate::app::wake::WakeSlot::new(),
    );
    container.resize(Size::new(300.0, 100.0));
    container.rebuild();
    container.layout();
    focus.request_focus();
    container.rebuild();
    container.layout();
    assert!(focus.is_focused());
    let capture = container.render_recorded().boundary_slices()[0].capture_id;

    let _ = container.handle_input_outcome(key_event(Key::Character('a'), Some("a")));
    container.rebuild();
    container.layout();

    let root = container.reconciler().root().unwrap();
    let field = mounted_field(root).unwrap();
    assert_eq!(field.caret_offsets.len(), 2, "the field is measured again");
    assert!(!root.any_dirty(), "the rebuild leaves the tree clean");
    let recorded = container.render_recorded();
    assert!(
        paints_text(recorded.primitives(), "a"),
        "the frame after the keystroke shows the typed value"
    );
    assert_ne!(recorded.boundary_slices()[0].capture_id, capture);
}
