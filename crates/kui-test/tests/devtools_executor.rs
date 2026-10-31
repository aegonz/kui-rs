//! Behavioral tests for the devtools input executor
//! (`kui::devtools::execute`).
//!
//! Mirrors the synthetic-input construction in `kui-test`'s `input.rs`:
//! the executor builds the same `InputEvent`/`PointerSignalEvent` shapes and
//! dispatches them through a live `ViewContainer`. The assertion here proves
//! a `Click { Target::Label }` reaches the button's gesture handler through
//! the resolved accessibility target.

use std::sync::{Arc, Mutex};

use kui::component::{
    BuildContext, DirtyFlags, Element, EventContext, EventFocus, EventHandler, EventOutcome,
    Focusable, InputEvent, InteractionModifiers, LayoutCtx, View,
};
use kui::composites::Button;
use kui::devtools::{DevtoolsCommand, DevtoolsResponse, Target};
use kui::gesture::PointerId;
use kui::input::{Key, KeyboardEvent, MouseButton, NamedKey};
use kui::interaction::{
    ElementId, FocusBehavior, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
};
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::render::RenderContext;
use kui_test::Harness;

#[derive(Debug, Default, PartialEq)]
struct PointerTrace {
    moves: Vec<Point>,
    ends: Vec<(SessionEndReason, Point)>,
}

struct TraceSessionHandler {
    trace: Arc<Mutex<PointerTrace>>,
}

impl SessionHandler for TraceSessionHandler {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        self.trace.lock().unwrap().moves.push(ctx.cursor());
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        self.trace.lock().unwrap().ends.push((reason, ctx.cursor()));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeMode {
    ExclusiveSession,
    CaptureOnly,
}

#[derive(Clone)]
struct PointerProbe {
    id: ElementId,
    mode: ProbeMode,
    trace: Arc<Mutex<PointerTrace>>,
}

struct PointerProbeElement {
    id: ElementId,
    mode: ProbeMode,
    trace: Arc<Mutex<PointerTrace>>,
    dirty: DirtyFlags,
}

impl View for PointerProbe {
    type Element = PointerProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PointerProbeElement {
            id: self.id,
            mode: self.mode,
            trace: Arc::clone(&self.trace),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.mode != self.mode;
        element.mode = self.mode;
        element.trace = Arc::clone(&self.trace);
        element.dirty.clear_all();
        changed
    }
}

impl Element for PointerProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(200.0, 100.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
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

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }
}

impl Focusable for PointerProbeElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }
}

impl EventHandler for PointerProbeElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x,
                y,
                ..
            } => {
                if self.mode == ProbeMode::ExclusiveSession {
                    assert!(ctx.request_session(PointerSession::exclusive(
                        PointerId::mouse_button(MouseButton::Left),
                        self.id,
                        Point::new(*x, *y),
                        Box::new(TraceSessionHandler {
                            trace: Arc::clone(&self.trace),
                        }),
                    )));
                    EventOutcome::focus(self.id)
                } else {
                    EventOutcome::capture_current(ctx).with_focus(EventFocus::Focus(self.id))
                }
            }
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: false,
                ..
            } => EventOutcome::handled(),
            InputEvent::Keyboard {
                event:
                    KeyboardEvent::Pressed {
                        key: Key::Named(NamedKey::Escape),
                        ..
                    },
                ..
            } => EventOutcome::end_pointer_session_current(ctx),
            _ => EventOutcome::ignored(),
        }
    }
}

fn pointer_probe_harness(mode: ProbeMode) -> (Harness, ElementId, Arc<Mutex<PointerTrace>>) {
    let id = ElementId::new();
    let trace = Arc::new(Mutex::new(PointerTrace::default()));
    let view = PointerProbe {
        id,
        mode,
        trace: Arc::clone(&trace),
    };
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(200.0, 100.0)
        .build(move || Box::new(view.clone()));
    harness.pump_until_idle();
    (harness, id, trace)
}

fn point(x: f32, y: f32) -> Target {
    Target::Point { x, y }
}

fn acted(
    harness: &mut Harness,
    command: DevtoolsCommand,
) -> (bool, kui::devtools::InteractionState) {
    match kui::devtools::execute(harness.container_mut(), &command) {
        DevtoolsResponse::Acted { handled, state } => (handled, state),
        other => panic!("expected Acted, got {other:?}"),
    }
}

fn assert_no_pointer_owner(state: &kui::devtools::InteractionState) {
    assert_eq!(state.captured, None);
    assert_eq!(state.pointer_session_holder, None);
    assert_eq!(state.pointer_session_routing, None);
}

/// Build a 200x100 view holding one button labelled "Press", key "press-btn".
fn button_app() -> Box<dyn kui::AnyView> {
    Box::new(
        Button::text("Press")
            .accessibility_label("Press")
            .key("press-btn"),
    )
}

#[test]
fn click_by_label_is_handled() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(200.0, 100.0)
        .build(button_app);
    h.pump_until_idle();
    let resp = kui::devtools::execute(
        h.container_mut(),
        &DevtoolsCommand::Click {
            target: Target::Label("Press".into()),
        },
    );
    match resp {
        DevtoolsResponse::Acted { handled, .. } => assert!(handled, "click not handled"),
        other => panic!("expected Acted, got {other:?}"),
    }
}

#[test]
fn find_by_label_returns_bounds() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(200.0, 100.0)
        .build(button_app);
    h.pump_until_idle();
    let resp = kui::devtools::execute(
        h.container_mut(),
        &DevtoolsCommand::Find {
            target: Target::Label("Press".into()),
        },
    );
    match resp {
        DevtoolsResponse::Resolved { node } => {
            assert_eq!(node.label.as_deref(), Some("Press"));
            assert!(node.bounds.is_some(), "missing bounds");
        }
        other => panic!("expected Resolved, got {other:?}"),
    }
}

#[test]
fn find_by_key_returns_bounds() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(200.0, 100.0)
        .build(button_app);
    h.pump_until_idle();
    let resp = kui::devtools::execute(
        h.container_mut(),
        &DevtoolsCommand::Find {
            target: Target::Key("press-btn".into()),
        },
    );
    assert!(matches!(resp, DevtoolsResponse::Resolved { node } if node.bounds.is_some()));
}

#[test]
fn tree_lists_the_button() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(200.0, 100.0)
        .build(button_app);
    h.pump_until_idle();
    let resp = kui::devtools::execute(h.container_mut(), &DevtoolsCommand::Tree);
    match resp {
        DevtoolsResponse::Tree { nodes } => {
            assert!(nodes.iter().any(|n| n.label.as_deref() == Some("Press")));
        }
        other => panic!("expected Tree, got {other:?}"),
    }
}

#[test]
fn wait_idle_settles() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(200.0, 100.0)
        .build(button_app);
    let resp = kui::devtools::execute(h.container_mut(), &DevtoolsCommand::WaitIdle);
    assert!(
        matches!(resp, DevtoolsResponse::Idle { .. }),
        "got {resp:?}"
    );
}

#[test]
fn pointer_release_without_move_uses_release_target() {
    let (mut harness, _holder, trace) = pointer_probe_harness(ProbeMode::ExclusiveSession);

    let (down_handled, down_state) = acted(
        &mut harness,
        DevtoolsCommand::PointerDown {
            target: point(10.0, 15.0),
        },
    );
    assert!(down_handled);
    assert!(down_state.pointer_session_holder.is_some());

    let (up_handled, up_state) = acted(
        &mut harness,
        DevtoolsCommand::PointerUp {
            target: point(170.0, 85.0),
        },
    );
    assert!(up_handled);
    assert_no_pointer_owner(&up_state);
    assert_eq!(
        *trace.lock().unwrap(),
        PointerTrace {
            moves: Vec::new(),
            ends: vec![(SessionEndReason::PointerUp, Point::new(170.0, 85.0))],
        },
    );
}

#[test]
fn pointer_commands_can_be_interleaved_with_escape() {
    let (mut harness, _holder, trace) = pointer_probe_harness(ProbeMode::ExclusiveSession);
    let _ = acted(&mut harness, DevtoolsCommand::WindowFocus { focused: true });
    let _ = acted(
        &mut harness,
        DevtoolsCommand::PointerDown {
            target: point(20.0, 20.0),
        },
    );
    let _ = acted(
        &mut harness,
        DevtoolsCommand::PointerMove {
            target: point(120.0, 60.0),
        },
    );

    let (escape_handled, escape_state) = acted(
        &mut harness,
        DevtoolsCommand::Key {
            name: "Escape".into(),
        },
    );
    assert!(escape_handled);
    assert_no_pointer_owner(&escape_state);
    let (_, release_state) = acted(
        &mut harness,
        DevtoolsCommand::PointerUp {
            target: point(180.0, 90.0),
        },
    );
    assert_no_pointer_owner(&release_state);
    assert_eq!(
        *trace.lock().unwrap(),
        PointerTrace {
            moves: vec![Point::new(120.0, 60.0)],
            ends: vec![(SessionEndReason::HandlerRequested, Point::new(120.0, 60.0),)],
        },
    );
}

#[test]
fn window_focus_lost_ends_active_pointer_session() {
    let (mut harness, _holder, trace) = pointer_probe_harness(ProbeMode::ExclusiveSession);
    let _ = acted(&mut harness, DevtoolsCommand::WindowFocus { focused: true });
    let _ = acted(
        &mut harness,
        DevtoolsCommand::PointerDown {
            target: point(35.0, 45.0),
        },
    );

    let (blur_handled, blur_state) = acted(
        &mut harness,
        DevtoolsCommand::WindowFocus { focused: false },
    );
    assert!(blur_handled);
    assert_no_pointer_owner(&blur_state);
    let _ = acted(
        &mut harness,
        DevtoolsCommand::PointerUp {
            target: point(190.0, 95.0),
        },
    );
    assert_eq!(
        trace.lock().unwrap().ends,
        vec![(SessionEndReason::WindowBlur, Point::new(35.0, 45.0))],
    );
}

#[test]
fn acted_state_reports_capture_and_pointer_session() {
    let (mut capture_harness, capture_id, _trace) = pointer_probe_harness(ProbeMode::CaptureOnly);
    let (_, captured_state) = acted(
        &mut capture_harness,
        DevtoolsCommand::PointerDown {
            target: point(10.0, 10.0),
        },
    );
    assert_eq!(captured_state.captured, Some(capture_id.raw()));
    assert_eq!(captured_state.pointer_session_holder, None);
    assert_eq!(captured_state.pointer_session_routing, None);
    let (_, capture_release_state) = acted(
        &mut capture_harness,
        DevtoolsCommand::PointerUp {
            target: point(190.0, 90.0),
        },
    );
    assert_no_pointer_owner(&capture_release_state);

    let (mut session_harness, session_id, _trace) =
        pointer_probe_harness(ProbeMode::ExclusiveSession);
    let (_, session_state) = acted(
        &mut session_harness,
        DevtoolsCommand::PointerDown {
            target: point(20.0, 20.0),
        },
    );
    assert_eq!(session_state.captured, None);
    assert_eq!(session_state.pointer_session_holder, Some(session_id.raw()));
    assert_eq!(
        session_state.pointer_session_routing.as_deref(),
        Some("Exclusive"),
    );
    let (_, session_release_state) = acted(
        &mut session_harness,
        DevtoolsCommand::PointerUp {
            target: point(180.0, 80.0),
        },
    );
    assert_no_pointer_owner(&session_release_state);
}
