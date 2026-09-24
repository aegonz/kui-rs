//! Generic conformance tests for exclusive pointer-session ownership.
//!
//! These fixtures deliberately know nothing about any consumer widget. They
//! exercise the framework contract through mounted elements and privately
//! authenticated [`EventContext`] instances created by normal dispatch.

use super::*;
use crate::component::{DirtyFlags, ElementNode};
use crate::gesture::{DragPhase, Gesture, PointerId, PressPhase};
use crate::interaction::{ElementId, PointerSession, SessionCtx, SessionEndReason, SessionHandler};
use crate::reconciler::Reconciler;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Default, PartialEq)]
struct SessionTrace {
    moves: Vec<Point>,
    ends: Vec<(SessionEndReason, Point)>,
}

fn assert_terminal_once(trace: &SessionTrace, reason: SessionEndReason, cursor: Point) {
    assert_eq!(trace.ends, vec![(reason, cursor)]);
}

struct TraceSessionHandler {
    trace: Arc<Mutex<SessionTrace>>,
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
enum RequestTrigger {
    Disabled,
    RawPress,
    PressGesture,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DragClaimTrace {
    starts: usize,
    updates: usize,
    ends: usize,
    cancels: usize,
}

/// A retained, non-hit-testing session holder around one interactive leaf.
///
/// Normal routing targets the leaf and authenticates this holder while the
/// press bubbles through it. The probe can submit one or more competing
/// sessions, optionally request raw capture, and start either from the raw
/// press or from the arena's `Press::Started` delivery.
#[derive(Clone)]
struct ExclusiveSessionProbe {
    traces: Vec<Arc<Mutex<SessionTrace>>>,
    trigger: RequestTrigger,
    request_raw_capture: bool,
    revision: u32,
    holder_ids: Arc<Mutex<Vec<ElementId>>>,
    capture_losses: Arc<AtomicUsize>,
    drag_claim: Arc<Mutex<DragClaimTrace>>,
}

struct ExclusiveSessionProbeElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    traces: Vec<Arc<Mutex<SessionTrace>>>,
    trigger: RequestTrigger,
    request_raw_capture: bool,
    revision: u32,
    holder_ids: Arc<Mutex<Vec<ElementId>>>,
    capture_losses: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

struct ProbeHitLeaf {
    id: ElementId,
    drag_claim: Arc<Mutex<DragClaimTrace>>,
    dirty: DirtyFlags,
}

impl View for ExclusiveSessionProbe {
    type Element = ExclusiveSessionProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        self.holder_ids.lock().unwrap().push(id);
        ExclusiveSessionProbeElement {
            id,
            child: ElementNode::new(ProbeHitLeaf {
                id: ElementId::new(),
                drag_claim: Arc::clone(&self.drag_claim),
                dirty: DirtyFlags::needs_rebuild(),
            }),
            child_bounds: Rect::ZERO,
            traces: self.traces.clone(),
            trigger: self.trigger,
            request_raw_capture: self.request_raw_capture,
            revision: self.revision,
            holder_ids: Arc::clone(&self.holder_ids),
            capture_losses: Arc::clone(&self.capture_losses),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.revision != self.revision
            || element.trigger != self.trigger
            || element.request_raw_capture != self.request_raw_capture;
        element.traces = self.traces.clone();
        element.trigger = self.trigger;
        element.request_raw_capture = self.request_raw_capture;
        element.revision = self.revision;
        element.holder_ids = Arc::clone(&self.holder_ids);
        element.capture_losses = Arc::clone(&self.capture_losses);
        element.holder_ids.lock().unwrap().push(element.id);
        element.dirty.clear_rebuild();
        changed
    }
}

impl ExclusiveSessionProbeElement {
    fn request_sessions(&self, ctx: &EventContext, origin: Point) {
        for trace in &self.traces {
            assert!(
                ctx.request_session(PointerSession::exclusive(
                    PointerId::mouse_button(MouseButton::Left),
                    self.id,
                    origin,
                    Box::new(TraceSessionHandler {
                        trace: Arc::clone(trace),
                    }),
                )),
                "the live, privately authenticated dispatch context must accept the request",
            );
        }
    }

    fn accepted_press_outcome(&self, ctx: &EventContext) -> EventOutcome {
        if self.request_raw_capture {
            EventOutcome::capture_current(ctx)
        } else {
            EventOutcome::handled()
        }
    }
}

impl Element for ExclusiveSessionProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.child.render(ctx, size);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for ExclusiveSessionProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if matches!(event, InputEvent::PointerCaptureLost { .. }) {
            self.capture_losses.fetch_add(1, Ordering::SeqCst);
            EventOutcome::handled()
        } else {
            EventOutcome::ignored()
        }
    }

    fn on_bubble(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        let InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        if self.trigger != RequestTrigger::RawPress {
            return EventOutcome::ignored();
        }
        self.request_sessions(ctx, Point::new(*x, *y));
        self.accepted_press_outcome(ctx)
    }

    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        let Gesture::Press {
            button: MouseButton::Left,
            phase: PressPhase::Started,
            position,
            ..
        } = gesture
        else {
            return EventOutcome::ignored();
        };
        if self.trigger != RequestTrigger::PressGesture {
            return EventOutcome::ignored();
        }
        self.request_sessions(ctx, *position);
        if self.request_raw_capture {
            EventOutcome::capture_current(ctx)
        } else {
            // Keep bubbling so real ancestor recognizers enter their normal
            // press lifecycle before exclusive promotion cancels it.
            EventOutcome::ignored()
        }
    }
}

impl Element for ProbeHitLeaf {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for ProbeHitLeaf {
    fn on_gesture(
        &mut self,
        gesture: &Gesture,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        let mut trace = self.drag_claim.lock().unwrap();
        match gesture {
            Gesture::Drag {
                phase: DragPhase::Started,
                ..
            } => trace.starts += 1,
            Gesture::Drag {
                phase: DragPhase::Updated,
                ..
            } => trace.updates += 1,
            Gesture::Drag {
                phase: DragPhase::Ended,
                ..
            } => trace.ends += 1,
            Gesture::Drag {
                phase: DragPhase::Cancelled,
                ..
            } => trace.cancels += 1,
            _ => return EventOutcome::ignored(),
        }
        EventOutcome::handled()
    }
}

fn probe_hit_leaf_id(element: &dyn AnyElement) -> Option<ElementId> {
    if element.as_any().is::<ProbeHitLeaf>() {
        return Some(element.element_id());
    }
    element
        .children()
        .iter()
        .find_map(|child| probe_hit_leaf_id(child.as_ref()))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct AncestorGestureTrace {
    taps: usize,
    press_starts: usize,
    press_ends: usize,
    press_cancels: usize,
    drag_starts: usize,
    drag_ends: usize,
    drag_cancels: usize,
}

/// Generic ancestor recognizer used to prove that exclusive promotion clears
/// the pre-existing arena lifecycle before the release can be claimed.
#[derive(Clone)]
struct AncestorGestureProbe<V> {
    child: V,
    trace: Arc<Mutex<AncestorGestureTrace>>,
}

struct AncestorGestureProbeElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    trace: Arc<Mutex<AncestorGestureTrace>>,
    dirty: DirtyFlags,
}

impl<V: View> View for AncestorGestureProbe<V> {
    type Element = AncestorGestureProbeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AncestorGestureProbeElement {
            id: ElementId::new(),
            child: ElementNode::from_view(&self.child, ctx),
            child_bounds: Rect::ZERO,
            trace: Arc::clone(&self.trace),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        element.trace = Arc::clone(&self.trace);
        let (outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        assert!(
            type_matched,
            "the statically typed ancestor fixture must retain its child type",
        );
        element.dirty.clear_rebuild();
        outcome.any_change()
    }
}

impl Element for AncestorGestureProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.child.render(ctx, size);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for AncestorGestureProbeElement {
    fn on_gesture(
        &mut self,
        gesture: &Gesture,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        let mut trace = self.trace.lock().unwrap();
        match gesture {
            Gesture::Tap { .. } => trace.taps += 1,
            Gesture::Press {
                phase: PressPhase::Started,
                ..
            } => trace.press_starts += 1,
            Gesture::Press {
                phase: PressPhase::Ended,
                ..
            } => trace.press_ends += 1,
            Gesture::Press {
                phase: PressPhase::Cancelled,
                ..
            } => trace.press_cancels += 1,
            Gesture::Drag {
                phase: DragPhase::Started,
                ..
            } => trace.drag_starts += 1,
            Gesture::Drag {
                phase: DragPhase::Ended,
                ..
            } => trace.drag_ends += 1,
            Gesture::Drag {
                phase: DragPhase::Cancelled,
                ..
            } => trace.drag_cancels += 1,
            Gesture::Drag {
                phase: DragPhase::Updated,
                ..
            }
            | Gesture::LongPress { .. } => {}
        }
        EventOutcome::ignored()
    }
}

fn probe(
    traces: Vec<Arc<Mutex<SessionTrace>>>,
    trigger: RequestTrigger,
    request_raw_capture: bool,
    revision: u32,
    holder_ids: Arc<Mutex<Vec<ElementId>>>,
    capture_losses: Arc<AtomicUsize>,
    drag_claim: Arc<Mutex<DragClaimTrace>>,
) -> ExclusiveSessionProbe {
    ExclusiveSessionProbe {
        traces,
        trigger,
        request_raw_capture,
        revision,
        holder_ids,
        capture_losses,
        drag_claim,
    }
}

fn mounted_probe(
    traces: Vec<Arc<Mutex<SessionTrace>>>,
    trigger: RequestTrigger,
    request_raw_capture: bool,
) -> (ViewContainer, Arc<Mutex<Vec<ElementId>>>, Arc<AtomicUsize>) {
    let holder_ids = Arc::new(Mutex::new(Vec::new()));
    let capture_losses = Arc::new(AtomicUsize::new(0));
    let drag_claim = Arc::new(Mutex::new(DragClaimTrace::default()));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let holder_ids = Arc::clone(&holder_ids);
        let capture_losses = Arc::clone(&capture_losses);
        move || {
            Box::new(probe(
                traces.clone(),
                trigger,
                request_raw_capture,
                0,
                Arc::clone(&holder_ids),
                Arc::clone(&capture_losses),
                Arc::clone(&drag_claim),
            ))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    (container, holder_ids, capture_losses)
}

fn left_button(pressed: bool, point: Point) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        x: point.x,
        y: point.y,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn mouse_move(point: Point) -> InputEvent {
    InputEvent::MouseMoved {
        x: point.x,
        y: point.y,
        timestamp: EventTimestamp::now(),
    }
}

fn assert_mounted_drag_claimant_is_wired(
    container: &mut ViewContainer,
    drag_claim: &Arc<Mutex<DragClaimTrace>>,
) {
    let control_press = Point::new(10.0, 10.0);
    let control_move = Point::new(25.0, 10.0);
    let control_release = Point::new(30.0, 10.0);
    container.handle_input(left_button(true, control_press));
    assert!(!container.interaction_state().has_session());
    container.handle_input(mouse_move(control_move));
    container.handle_input(left_button(false, control_release));
    assert_eq!(
        *drag_claim.lock().unwrap(),
        DragClaimTrace {
            starts: 1,
            ends: 1,
            ..DragClaimTrace::default()
        },
        "the mounted claimant must receive a complete routed drag in the control interaction",
    );
    assert!(!container.gesture_arena.has_active_press());
    assert!(!container.interaction_state().has_session());
    assert!(container.interaction_state().captured().is_none());
}

#[test]
fn exclusive_release_without_move_uses_terminal_cursor_and_ends_once() {
    let trace = Arc::new(Mutex::new(SessionTrace::default()));
    let (mut container, _, capture_losses) =
        mounted_probe(vec![Arc::clone(&trace)], RequestTrigger::RawPress, true);
    let press = Point::new(10.0, 10.0);
    let release = Point::new(80.0, 90.0);

    container.handle_input(left_button(true, press));
    assert!(container.interaction_state().has_session());
    assert!(
        container.interaction_state().captured().is_none(),
        "exclusive promotion must repair the probe's same-dispatch raw capture",
    );
    assert_eq!(
        capture_losses.load(Ordering::SeqCst),
        1,
        "capture repair must deliver one real PointerCaptureLost to the captured holder",
    );
    container.handle_input(left_button(false, release));

    let trace = trace.lock().unwrap();
    assert!(trace.moves.is_empty());
    assert_terminal_once(&trace, SessionEndReason::PointerUp, release);
    assert!(!container.interaction_state().has_session());
    assert!(container.interaction_state().captured().is_none());
}

#[test]
fn exclusive_session_prevents_ancestor_tap_press_and_drag_from_claiming_release() {
    let exclusive_enabled = Observable::new(false);
    let session_trace = Arc::new(Mutex::new(SessionTrace::default()));
    let gesture_trace = Arc::new(Mutex::new(AncestorGestureTrace::default()));
    let drag_claim = Arc::new(Mutex::new(DragClaimTrace::default()));
    let press_changes = Arc::new(Mutex::new(Vec::new()));
    let press_releases = Arc::new(Mutex::new(0_usize));
    let taps = Arc::new(Mutex::new(0_usize));
    let holder_ids = Arc::new(Mutex::new(Vec::new()));
    let capture_losses = Arc::new(AtomicUsize::new(0));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let exclusive_enabled = exclusive_enabled.clone();
        let session_trace = Arc::clone(&session_trace);
        let gesture_trace = Arc::clone(&gesture_trace);
        let drag_claim = Arc::clone(&drag_claim);
        let press_changes = Arc::clone(&press_changes);
        let press_releases = Arc::clone(&press_releases);
        let taps = Arc::clone(&taps);
        let holder_ids = Arc::clone(&holder_ids);
        let capture_losses = Arc::clone(&capture_losses);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let trigger = if ctx.read(&exclusive_enabled) {
                    RequestTrigger::PressGesture
                } else {
                    RequestTrigger::Disabled
                };
                let press_changes = Arc::clone(&press_changes);
                let press_releases = Arc::clone(&press_releases);
                let taps = Arc::clone(&taps);
                AncestorGestureProbe {
                    child: probe(
                        vec![Arc::clone(&session_trace)],
                        trigger,
                        false,
                        0,
                        Arc::clone(&holder_ids),
                        Arc::clone(&capture_losses),
                        Arc::clone(&drag_claim),
                    ),
                    trace: Arc::clone(&gesture_trace),
                }
                .on_press_change(move |pressed| {
                    press_changes.lock().unwrap().push(pressed);
                })
                .on_release(move || {
                    *press_releases.lock().unwrap() += 1;
                })
                .on_tap(move || {
                    *taps.lock().unwrap() += 1;
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let holder = holder_ids.lock().unwrap()[0];
    let drag_claimant = probe_hit_leaf_id(container.reconciler().root().unwrap())
        .expect("mounted drag claimant leaf");

    // Control/precondition: with exclusive acquisition disabled, this exact
    // mounted leaf is a real latched drag claimant. Crossing slop and
    // releasing must route Drag::Started and Drag::Ended to it.
    assert_mounted_drag_claimant_is_wired(&mut container, &drag_claim);

    // Reuse the same retained claimant for the exclusive case. Reset only
    // external observations, enable acquisition through a reactive rebuild,
    // and prove the holder/claimant identity did not remount.
    *drag_claim.lock().unwrap() = DragClaimTrace::default();
    *gesture_trace.lock().unwrap() = AncestorGestureTrace::default();
    press_changes.lock().unwrap().clear();
    *press_releases.lock().unwrap() = 0;
    *taps.lock().unwrap() = 0;
    exclusive_enabled.set(true);
    assert!(container.rebuild());
    container.layout();
    assert_eq!(holder_ids.lock().unwrap().last().copied(), Some(holder));
    assert_eq!(
        probe_hit_leaf_id(container.reconciler().root().unwrap()),
        Some(drag_claimant),
        "the control and exclusive interactions must use the exact same retained drag claimant",
    );

    let press = Point::new(10.0, 10.0);
    let moved = Point::new(75.0, 80.0);
    let release = Point::new(90.0, 90.0);

    container.handle_input(left_button(true, press));
    assert!(container.interaction_state().has_session());
    assert!(
        !container.gesture_arena.has_active_press(),
        "exclusive promotion must clear ancestor gesture recognition",
    );
    container.handle_input(mouse_move(moved));
    container.handle_input(left_button(false, release));

    let session_trace = session_trace.lock().unwrap();
    assert_eq!(session_trace.moves.as_slice(), &[moved]);
    assert_terminal_once(&session_trace, SessionEndReason::PointerUp, release);
    assert_eq!(press_changes.lock().unwrap().as_slice(), &[true, false]);
    assert_eq!(*press_releases.lock().unwrap(), 0);
    assert_eq!(*taps.lock().unwrap(), 0);
    assert_eq!(
        *gesture_trace.lock().unwrap(),
        AncestorGestureTrace {
            press_starts: 1,
            press_cancels: 1,
            ..AncestorGestureTrace::default()
        },
        "promotion may cancel the initiating press, but the release cannot complete tap/press/drag",
    );
    assert_eq!(
        *drag_claim.lock().unwrap(),
        DragClaimTrace::default(),
        "the same wired drag claimant must receive no drag lifecycle once the exclusive session owns move/release",
    );
    assert!(!container.interaction_state().has_session());
    assert!(container.interaction_state().captured().is_none());
}

#[test]
fn losing_authorized_session_request_receives_one_external_cancel() {
    let loser = Arc::new(Mutex::new(SessionTrace::default()));
    let winner = Arc::new(Mutex::new(SessionTrace::default()));
    let (mut container, _, _) = mounted_probe(
        vec![Arc::clone(&loser), Arc::clone(&winner)],
        RequestTrigger::RawPress,
        false,
    );
    let press = Point::new(12.0, 14.0);
    let release = Point::new(70.0, 75.0);

    container.handle_input(left_button(true, press));

    assert_terminal_once(
        &loser.lock().unwrap(),
        SessionEndReason::ExternalCancel,
        press,
    );
    assert!(winner.lock().unwrap().ends.is_empty());
    assert!(container.interaction_state().has_session());

    container.handle_input(left_button(false, release));

    assert_terminal_once(
        &loser.lock().unwrap(),
        SessionEndReason::ExternalCancel,
        press,
    );
    assert_terminal_once(
        &winner.lock().unwrap(),
        SessionEndReason::PointerUp,
        release,
    );
    assert!(!container.interaction_state().has_session());
}

#[test]
fn keyed_holder_survives_rebuild_and_removal_cancels_once() {
    let visible = Observable::new(true);
    let revision = Observable::new(0_u32);
    let trace = Arc::new(Mutex::new(SessionTrace::default()));
    let holder_ids = Arc::new(Mutex::new(Vec::new()));
    let capture_losses = Arc::new(AtomicUsize::new(0));
    let drag_claim = Arc::new(Mutex::new(DragClaimTrace::default()));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let visible = visible.clone();
        let revision = revision.clone();
        let trace = Arc::clone(&trace);
        let holder_ids = Arc::clone(&holder_ids);
        let capture_losses = Arc::clone(&capture_losses);
        let drag_claim = Arc::clone(&drag_claim);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new(if ctx.read(&visible) {
                    Box::new(
                        probe(
                            vec![Arc::clone(&trace)],
                            RequestTrigger::RawPress,
                            false,
                            ctx.read(&revision),
                            Arc::clone(&holder_ids),
                            Arc::clone(&capture_losses),
                            Arc::clone(&drag_claim),
                        )
                        .key("exclusive-session-holder"),
                    ) as Box<dyn AnyView>
                } else {
                    Box::new(Empty)
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let initial_holder = holder_ids.lock().unwrap()[0];
    let press = Point::new(8.0, 9.0);
    let moved = Point::new(65.0, 70.0);

    container.handle_input(left_button(true, press));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.holder),
        Some(initial_holder),
    );

    revision.set(1);
    assert!(container.rebuild());
    container.layout();
    assert_eq!(
        holder_ids.lock().unwrap().last().copied(),
        Some(initial_holder),
        "the keyed holder must preserve element identity across a normal rebuild",
    );
    container.handle_input(mouse_move(moved));
    assert_eq!(trace.lock().unwrap().moves.as_slice(), &[moved]);
    assert!(container.interaction_state().has_session());

    visible.set(false);
    assert!(container.rebuild());
    container.layout();

    assert_terminal_once(
        &trace.lock().unwrap(),
        SessionEndReason::ExternalCancel,
        moved,
    );
    assert!(!container.interaction_state().has_session());
    container.handle_input(mouse_move(Point::new(90.0, 95.0)));
    container.rebuild();
    container.layout();
    assert_terminal_once(
        &trace.lock().unwrap(),
        SessionEndReason::ExternalCancel,
        moved,
    );
}
