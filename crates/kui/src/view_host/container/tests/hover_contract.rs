//! Hover synthesis router-contract tests (main tree side).
//!
//! `ViewContainer` owns pointer routing across the main element tree and every
//! overlay subtree. These tests pin the shared hover invariants:
//!
//!   1. When the topmost interactive element under the cursor changes, the
//!      previously hovered element receives `MouseLeft` and the new one
//!      receives `PointerEntered`.
//!   2. Successive `MouseMoved` events that resolve to the same element do
//!      not re-fire `PointerEntered`.
//!   3. When the cursor leaves the host (window) or the host loses focus,
//!      the cached hover target receives `MouseLeft`.
//!
//! Overlay-stack, modal-lifecycle, and tooltip suites exercise the same host
//! router through overlay entries; adding a new scenario here should include a
//! matching overlay case when layering changes the expected result.

use super::*;
use crate::component::{
    BuildContext, Element, EventCapture, EventFocus, EventHandler, EventInvalidation, EventOutcome,
    HStack, LayoutCtx, View,
};
use crate::composites::ScrollbarVisibility;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};
use crate::render::RenderContext;
use parking_lot::Mutex as PlMutex;

#[derive(Default)]
struct HoverProbeState {
    enters: u32,
    leaves: u32,
    leave_outcome: Option<EventOutcome>,
}

type HoverProbeShared = Arc<PlMutex<HoverProbeState>>;

#[derive(Clone)]
struct HoverProbeView {
    id: ElementId,
    state: HoverProbeShared,
    width: f32,
    height: f32,
}

struct HoverProbeElement {
    id: ElementId,
    state: HoverProbeShared,
    width: f32,
    height: f32,
}

impl View for HoverProbeView {
    type Element = HoverProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        HoverProbeElement {
            id: self.id,
            state: self.state.clone(),
            width: self.width,
            height: self.height,
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for HoverProbeElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(self.width, self.height)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

fn make_container_with_probe(id: ElementId, state: HoverProbeShared) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(HoverProbeView {
            id,
            state: state.clone(),
            width: 200.0,
            height: 100.0,
        })
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container
}

fn make_container_with_two_probes(
    a_id: ElementId,
    b_id: ElementId,
    a_state: HoverProbeShared,
    b_state: HoverProbeShared,
) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(HStack::new((
            HoverProbeView {
                id: a_id,
                state: a_state.clone(),
                width: 100.0,
                height: 100.0,
            },
            HoverProbeView {
                id: b_id,
                state: b_state.clone(),
                width: 100.0,
                height: 100.0,
            },
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container
}

fn moved(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseMoved {
        x,
        y,
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn first_move_onto_element_synthesizes_mouse_entered() {
    let id = ElementId::new();
    let state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let mut container = make_container_with_probe(id, state.clone());

    container.handle_input(moved(10.0, 10.0));

    assert_eq!(state.lock().enters, 1);
    assert_eq!(state.lock().leaves, 0);
}

#[test]
fn moving_off_element_synthesizes_mouse_left() {
    let id = ElementId::new();
    let state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let mut container = make_container_with_probe(id, state.clone());

    container.handle_input(moved(10.0, 10.0));
    container.handle_input(moved(700.0, 500.0)); // outside probe bounds

    assert_eq!(state.lock().enters, 1);
    assert_eq!(state.lock().leaves, 1);
}

#[test]
fn moving_within_same_element_does_not_re_enter() {
    let id = ElementId::new();
    let state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let mut container = make_container_with_probe(id, state.clone());

    container.handle_input(moved(10.0, 10.0));
    container.handle_input(moved(20.0, 20.0));
    container.handle_input(moved(50.0, 30.0));

    assert_eq!(state.lock().enters, 1);
    assert_eq!(state.lock().leaves, 0);
}

#[test]
fn switching_targets_synthesizes_left_then_entered() {
    let a_id = ElementId::new();
    let b_id = ElementId::new();
    let a_state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let b_state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let mut container =
        make_container_with_two_probes(a_id, b_id, a_state.clone(), b_state.clone());

    // First probe occupies x∈[0,100], second occupies x∈[100,200].
    container.handle_input(moved(50.0, 50.0));
    assert_eq!(a_state.lock().enters, 1);
    assert_eq!(b_state.lock().enters, 0);

    container.handle_input(moved(150.0, 50.0));
    assert_eq!(a_state.lock().leaves, 1, "A must receive MouseLeft");
    assert_eq!(b_state.lock().enters, 1, "B must receive PointerEntered");
}

#[test]
fn stationary_pointer_scroll_synthesizes_leave_and_enter() {
    let a_id = ElementId::new();
    let b_id = ElementId::new();
    let a_state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let b_state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let a_for_view = Arc::clone(&a_state);
    let b_for_view = Arc::clone(&b_state);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    HoverProbeView {
                        id: a_id,
                        state: Arc::clone(&a_for_view),
                        width: 120.0,
                        height: 60.0,
                    },
                    HoverProbeView {
                        id: b_id,
                        state: Arc::clone(&b_for_view),
                        width: 120.0,
                        height: 60.0,
                    },
                ))
                .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(120.0, 60.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(120.0, 60.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(50.0, 30.0));
    assert_eq!(a_state.lock().enters, 1, "precondition: A is hovered");

    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -60.0 },
        x: 50.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        a_state.lock().leaves,
        1,
        "scrolling A out from under a stationary pointer must synthesize MouseLeft",
    );
    assert_eq!(
        b_state.lock().enters,
        1,
        "scrolling B under a stationary pointer must synthesize PointerEntered",
    );
    assert_eq!(container.interaction_state().hovered(), Some(b_id));
}

#[test]
fn window_focus_lost_synthesizes_mouse_left_on_hovered_element() {
    let id = ElementId::new();
    let state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let mut container = make_container_with_probe(id, state.clone());

    container.handle_input(moved(10.0, 10.0));
    assert_eq!(state.lock().enters, 1);

    container.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        state.lock().leaves,
        1,
        "WindowFocusLost must drain hover via MouseLeft",
    );
}

#[test]
fn mouse_left_window_synthesizes_mouse_left_on_hovered_element() {
    let id = ElementId::new();
    let state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let mut container = make_container_with_probe(id, state.clone());

    container.handle_input(moved(10.0, 10.0));
    assert_eq!(state.lock().enters, 1);

    container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(state.lock().leaves, 1);
}

#[test]
fn mouse_left_notifies_captured_hover_target_exactly_once() {
    let id = ElementId::new();
    let state = Arc::new(PlMutex::new(HoverProbeState::default()));
    let mut container = make_container_with_probe(id, state.clone());

    container.handle_input(moved(10.0, 10.0));
    container.interaction_state_mut().request_capture(id);
    container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        state.lock().leaves,
        1,
        "one element owning capture and hover is still one lifecycle target",
    );
    assert_eq!(
        container.interaction_state().captured(),
        Some(id),
        "window leave does not end a captured drag; blur owns terminal release",
    );
}

#[test]
fn pointer_teardown_preserves_structured_outcome_exactly_once() {
    let id = ElementId::new();
    let state = Arc::new(PlMutex::new(HoverProbeState {
        leave_outcome: Some(
            EventOutcome::handled()
                .with_invalidation(
                    EventInvalidation::LAYOUT
                        .union(EventInvalidation::HIT_TEST)
                        .union(EventInvalidation::ACCESSIBILITY),
                )
                .with_layout_target(id)
                .with_capture(EventCapture::ReleaseTarget(id))
                .with_focus(EventFocus::Focus(id)),
        ),
        ..HoverProbeState::default()
    }));
    let mut container = make_container_with_probe(id, Arc::clone(&state));

    container.handle_input(moved(10.0, 10.0));
    container.interaction_state_mut().request_capture(id);
    let outcome = container.handle_input_outcome(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(state.lock().leaves, 1, "the deduplicated target runs once");
    assert!(outcome.needs_layout());
    assert!(outcome.invalidation.contains(EventInvalidation::HIT_TEST));
    assert!(
        outcome
            .invalidation
            .contains(EventInvalidation::ACCESSIBILITY),
    );
    assert_eq!(outcome.layout_target, Some(id));
    assert_eq!(outcome.capture, EventCapture::ReleaseTarget(id));
    assert_eq!(outcome.focus, EventFocus::Focus(id));
    assert_eq!(container.interaction_state().captured(), None);
}

impl EventHandler for HoverProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { .. } => {
                self.state.lock().enters += 1;
                EventOutcome::handled()
            }
            InputEvent::MouseLeft { .. } => {
                let mut state = self.state.lock();
                state.leaves += 1;
                state.leave_outcome.unwrap_or_else(EventOutcome::handled)
            }
            _ => EventOutcome::ignored(),
        }
    }
}
