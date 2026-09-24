//! Hover path refresh and fallback when cached path goes stale.

use super::support::*;
use crate::composites::ScrollbarVisibility;

#[test]
fn mouse_move_restores_missing_hover_path_without_reentering() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Run")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(12.0, 12.0));
    let hovered = container
        .interaction_state()
        .hovered()
        .expect("button should be hovered");
    assert!(container.hover.path().is_some());

    container.hover.set_path(None);
    container.handle_input(moved(14.0, 14.0));

    assert_eq!(container.interaction_state().hovered(), Some(hovered));
    assert!(
        container.hover.path().is_some(),
        "same-target mouse movement should repopulate a missing hover path",
    );
}

#[test]
fn mouse_move_with_invalid_cached_hover_path_is_ignored() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Run")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(12.0, 12.0));
    let hovered = container
        .interaction_state()
        .hovered()
        .expect("button should be hovered");

    container.hover.set_path(Some(vec![usize::MAX].into()));

    assert!(
        !container.handle_input(moved(14.0, 14.0)),
        "an invalid cached path should fail closed without rerouting",
    );
    assert_eq!(container.interaction_state().hovered(), Some(hovered));
}

#[test]
fn invalid_cached_path_lookup_returns_none() {
    let mut container = test_container();
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    assert!(container.element_at_path_mut(&[usize::MAX]).is_none());
}

#[test]
fn press_started_gesture_without_cached_target_uses_hit_path() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Run")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let gesture = Gesture::Press {
        pointer_id: PointerId::MOUSE,
        button: MouseButton::Left,
        modifiers: crate::input::Modifiers::default(),
        phase: PressPhase::Started,
        position: Point::new(12.0, 12.0),
    };

    assert_eq!(container.route_gesture(&gesture), EventOutcome::ignored());
}

#[test]
fn hit_test_margin_extends_spatial_cursor_region() {
    let id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || Box::new(MarginCursorView { id }));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(24.0, 10.0));

    assert_eq!(container.interaction_state().hovered(), Some(id));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
        "spatial hit-testing should honor hit-test margins outside layout bounds",
    );
}

#[test]
fn scroll_rehit_preserves_hover_inside_margin_outside_raw_child_bounds() {
    let id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            ScrollView::vertical(
                VStack::new((MarginCursorView { id }, RectView::new().size(40.0, 100.0)))
                    .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(40.0, 20.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(40.0, 20.0));
    container.rebuild();
    container.layout();

    // x=24 lies outside the child's raw 20px width but inside its 8px margin
    // and the ScrollView's clip.
    container.handle_input(moved(24.0, 10.0));
    assert_eq!(container.interaction_state().hovered(), Some(id));

    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -1.0 },
        x: 24.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        container.interaction_state().hovered(),
        Some(id),
        "fresh scroll re-hit must use the same margin and ancestor-clip semantics as the spatial index",
    );
}
