//! Pointer-session move/end invalidation folding.
//!
//! A handler-requested end produces two independent session contexts:
//! `on_move` first, then `on_end`. Their invalidations must be folded with
//! the same conservative [`EventOutcome::or`] semantics used everywhere else;
//! in particular, a layout target attached to a paint-only callback must not
//! erase the other callback's attributed layout request.

use super::*;
use crate::component::{DirtyFlags, ElementNode, EventHandler, EventInvalidation};
use crate::gesture::PointerId;
use crate::interaction::{
    PointerSession, SessionCtx, SessionEndReason, SessionHandler, SessionRouting,
};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

struct EndingInvalidationHandler {
    move_invalidation: EventInvalidation,
    move_target: ElementId,
    end_invalidation: EventInvalidation,
    end_target: ElementId,
}

#[derive(Clone, Copy)]
struct RebuildSessionCancellationProbe {
    cancel_session: bool,
}

struct RebuildSessionCancellationProbeElement {
    id: ElementId,
    dirty: DirtyFlags,
}

#[derive(Clone, Copy)]
struct CurrentHolderCancellationProbe {
    cancel_session: bool,
}

struct CurrentHolderCancellationProbeElement {
    id: ElementId,
    cancel_session: bool,
    active: bool,
    dirty: DirtyFlags,
}

impl View for CurrentHolderCancellationProbe {
    type Element = CurrentHolderCancellationProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CurrentHolderCancellationProbeElement {
            id: ElementId::new(),
            cancel_session: self.cancel_session,
            active: true,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let changed = element.cancel_session != self.cancel_session;
        element.cancel_session = self.cancel_session;
        if self.cancel_session {
            ctx.cancel_pointer_session();
        }
        // The conservative leaf contract deliberately enters the structural
        // reconcile-before-layout epoch so this fixture exercises coherent
        // current-holder resolution across that boundary.
        changed
    }
}

impl Element for CurrentHolderCancellationProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, 100.0))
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
}

struct ClearCurrentHolderOnCancel {
    reasons: Arc<Mutex<Vec<SessionEndReason>>>,
}

impl SessionHandler for ClearCurrentHolderOnCancel {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        self.reasons.lock().unwrap().push(reason);
        if reason == SessionEndReason::ExternalCancel
            && let Some((holder, _bounds)) =
                ctx.holder_mut::<CurrentHolderCancellationProbeElement>()
        {
            holder.active = false;
        }
    }
}

impl View for RebuildSessionCancellationProbe {
    type Element = RebuildSessionCancellationProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        RebuildSessionCancellationProbeElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        if self.cancel_session {
            ctx.cancel_pointer_session();
        }
        false
    }
}

impl Element for RebuildSessionCancellationProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, 100.0))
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
}

fn rebuild_cancellation_probe_id(element: &dyn AnyElement) -> Option<ElementId> {
    if element
        .as_any()
        .is::<RebuildSessionCancellationProbeElement>()
    {
        return Some(element.element_id());
    }
    element
        .children()
        .iter()
        .find_map(|child| rebuild_cancellation_probe_id(child.as_ref()))
}

fn current_holder_cancellation_probe(
    element: &dyn AnyElement,
) -> Option<&CurrentHolderCancellationProbeElement> {
    if let Some(probe) = element
        .as_any()
        .downcast_ref::<CurrentHolderCancellationProbeElement>()
    {
        return Some(probe);
    }
    element
        .children()
        .iter()
        .find_map(|child| current_holder_cancellation_probe(child.as_ref()))
}

fn deep_wide_session_probe_view() -> Box<dyn AnyView> {
    let mut target: Box<dyn AnyView> = Box::new(RebuildSessionCancellationProbe {
        cancel_session: false,
    });
    for _ in 0..64 {
        target = Box::new(VStack::new(vec![target]));
    }
    let mut siblings = (0..512)
        .map(|_| Box::new(Empty) as Box<dyn AnyView>)
        .collect::<Vec<_>>();
    siblings.push(target);
    Box::new(VStack::new(siblings))
}

impl SessionHandler for EndingInvalidationHandler {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        ctx.invalidate(self.move_invalidation);
        ctx.invalidate_layout_target(self.move_target);
        ctx.request_end();
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        ctx.invalidate(self.end_invalidation);
        ctx.invalidate_layout_target(self.end_target);
    }
}

fn ending_session_outcome(
    move_invalidation: EventInvalidation,
    end_invalidation: EventInvalidation,
) -> (EventOutcome, ElementId, ElementId) {
    let mut container = test_container();
    let holder = ElementId::new();
    let move_target = ElementId::new();
    let end_target = ElementId::new();
    let session = PointerSession::cooperative(
        PointerId::mouse_button(MouseButton::Left),
        holder,
        Point::ZERO,
        Box::new(EndingInvalidationHandler {
            move_invalidation,
            move_target,
            end_invalidation,
            end_target,
        }),
    );
    container.interaction_state_mut().start_session(session);

    let outcome = container.route_session_move(10.0, 20.0);
    assert!(
        !container.interaction_state().has_session(),
        "request_end must finish the session after folding both callbacks",
    );
    (outcome, move_target, end_target)
}

#[derive(Clone)]
struct CapturedReleaseProbe {
    releases: Arc<AtomicUsize>,
}

struct CapturedReleaseProbeElement {
    id: ElementId,
    releases: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

impl View for CapturedReleaseProbe {
    type Element = CapturedReleaseProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CapturedReleaseProbeElement {
            id: ElementId::new(),
            releases: Arc::clone(&self.releases),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.releases = Arc::clone(&self.releases);
        false
    }
}

impl Element for CapturedReleaseProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, 100.0))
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
}

impl EventHandler for CapturedReleaseProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if matches!(event, InputEvent::MouseButton { pressed: false, .. }) {
            self.releases.fetch_add(1, Ordering::SeqCst);
            EventOutcome::redraw()
        } else {
            EventOutcome::ignored()
        }
    }
}

#[derive(Clone)]
struct CancelRequestProbe {
    nested_calls: Arc<Mutex<Vec<(SessionEndReason, Point)>>>,
}

struct CancelRequestProbeElement {
    id: ElementId,
    nested_calls: Arc<Mutex<Vec<(SessionEndReason, Point)>>>,
    dirty: DirtyFlags,
}

impl View for CancelRequestProbe {
    type Element = CancelRequestProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CancelRequestProbeElement {
            id: ElementId::new(),
            nested_calls: Arc::clone(&self.nested_calls),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.nested_calls = Arc::clone(&self.nested_calls);
        false
    }
}

impl Element for CancelRequestProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, 100.0))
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

    fn long_press_duration(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_millis(1))
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for CancelRequestProbeElement {
    fn on_gesture(
        &mut self,
        gesture: &crate::gesture::Gesture,
        ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        match gesture {
            crate::gesture::Gesture::Press {
                phase: crate::gesture::PressPhase::Started,
                ..
            } => EventOutcome::handled(),
            crate::gesture::Gesture::Press {
                phase: crate::gesture::PressPhase::Cancelled,
                ..
            } => {
                assert!(ctx.request_session(observed_session(
                    SessionRouting::Cooperative,
                    self.id,
                    Arc::clone(&self.nested_calls),
                    EventInvalidation::NONE,
                    None,
                )));
                EventOutcome::handled()
            }
            crate::gesture::Gesture::LongPress { .. } => {
                assert!(ctx.request_session(observed_session(
                    SessionRouting::Cooperative,
                    self.id,
                    Arc::clone(&self.nested_calls),
                    EventInvalidation::NONE,
                    None,
                )));
                EventOutcome::handled()
            }
            _ => EventOutcome::ignored(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalRequestMode {
    RawRelease,
    ClaimedRelease,
    CaptureLost,
}

#[derive(Clone)]
struct TerminalRequestProbe {
    mode: TerminalRequestMode,
    ends: Arc<Mutex<Vec<(SessionEndReason, Point)>>>,
}

struct TerminalRequestProbeElement {
    id: ElementId,
    mode: TerminalRequestMode,
    ends: Arc<Mutex<Vec<(SessionEndReason, Point)>>>,
    dirty: DirtyFlags,
}

impl View for TerminalRequestProbe {
    type Element = TerminalRequestProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        TerminalRequestProbeElement {
            id: ElementId::new(),
            mode: self.mode,
            ends: Arc::clone(&self.ends),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.mode = self.mode;
        element.ends = Arc::clone(&self.ends);
        false
    }
}

impl Element for TerminalRequestProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, 100.0))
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
}

impl TerminalRequestProbeElement {
    fn request_terminal_session(&self, ctx: &EventContext) -> EventOutcome {
        assert!(ctx.request_session(observed_session(
            SessionRouting::Cooperative,
            self.id,
            Arc::clone(&self.ends),
            EventInvalidation::NONE,
            None,
        )));
        EventOutcome::handled()
    }
}

impl EventHandler for TerminalRequestProbeElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match (self.mode, event) {
            (TerminalRequestMode::RawRelease, InputEvent::MouseButton { pressed: false, .. })
            | (TerminalRequestMode::CaptureLost, InputEvent::PointerCaptureLost { .. }) => {
                self.request_terminal_session(ctx)
            }
            (TerminalRequestMode::CaptureLost, InputEvent::MouseButton { pressed: true, .. }) => {
                EventOutcome::capture_current(ctx)
            }
            _ => EventOutcome::ignored(),
        }
    }

    fn on_gesture(
        &mut self,
        gesture: &crate::gesture::Gesture,
        ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if self.mode != TerminalRequestMode::ClaimedRelease {
            return EventOutcome::ignored();
        }
        match gesture {
            crate::gesture::Gesture::Tap { .. } => self.request_terminal_session(ctx),
            crate::gesture::Gesture::Press { .. } => EventOutcome::handled(),
            _ => EventOutcome::ignored(),
        }
    }
}

type SessionEndLog = Arc<Mutex<Vec<(SessionEndReason, Point)>>>;

fn terminal_request_rig(mode: TerminalRequestMode) -> (ViewContainer, SessionEndLog) {
    let ends = Arc::new(Mutex::new(Vec::new()));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let ends = Arc::clone(&ends);
        move || {
            Box::new(TerminalRequestProbe {
                mode,
                ends: Arc::clone(&ends),
            })
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    (container, ends)
}

#[derive(Clone)]
struct CompetingSessionView {
    child_pressed: Arc<AtomicBool>,
    parent_pressed: Arc<AtomicBool>,
    child_ends: Arc<Mutex<Vec<SessionEndReason>>>,
    parent_ends: Arc<Mutex<Vec<SessionEndReason>>>,
    ids: Arc<Mutex<Option<(ElementId, ElementId)>>>,
}

struct CompetingSessionElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    pressed: Arc<AtomicBool>,
    ends: Arc<Mutex<Vec<SessionEndReason>>>,
    dirty: DirtyFlags,
}

struct CompetingSessionChildElement {
    id: ElementId,
    pressed: Arc<AtomicBool>,
    ends: Arc<Mutex<Vec<SessionEndReason>>>,
    dirty: DirtyFlags,
}

struct PressCleanupHandler {
    pressed: Arc<AtomicBool>,
    ends: Arc<Mutex<Vec<SessionEndReason>>>,
}

impl SessionHandler for PressCleanupHandler {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        self.pressed.store(false, Ordering::SeqCst);
        self.ends.lock().unwrap().push(reason);
    }
}

fn request_press_session(
    id: ElementId,
    pressed: &Arc<AtomicBool>,
    ends: &Arc<Mutex<Vec<SessionEndReason>>>,
    event: &InputEvent,
    ctx: &EventContext,
) -> EventOutcome {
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
    pressed.store(true, Ordering::SeqCst);
    let accepted = ctx.request_session(PointerSession::cooperative(
        PointerId::mouse_button(MouseButton::Left),
        id,
        Point::new(*x, *y),
        Box::new(PressCleanupHandler {
            pressed: Arc::clone(pressed),
            ends: Arc::clone(ends),
        }),
    ));
    if accepted {
        EventOutcome::handled()
    } else {
        pressed.store(false, Ordering::SeqCst);
        EventOutcome::ignored()
    }
}

impl View for CompetingSessionView {
    type Element = CompetingSessionElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let parent_id = ElementId::new();
        let child_id = ElementId::new();
        *self.ids.lock().unwrap() = Some((child_id, parent_id));
        CompetingSessionElement {
            id: parent_id,
            children: vec![ElementNode::new(CompetingSessionChildElement {
                id: child_id,
                pressed: Arc::clone(&self.child_pressed),
                ends: Arc::clone(&self.child_ends),
                dirty: DirtyFlags::needs_rebuild(),
            })],
            child_bounds: Vec::new(),
            pressed: Arc::clone(&self.parent_pressed),
            ends: Arc::clone(&self.parent_ends),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for CompetingSessionElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.children[0], constraints, true);
        self.child_bounds.clear();
        self.child_bounds.push(Rect::new(Point::ZERO, size));
        size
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for CompetingSessionElement {
    fn on_bubble(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        request_press_session(self.id, &self.pressed, &self.ends, event, ctx)
    }
}

impl Element for CompetingSessionChildElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, 100.0))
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
}

impl EventHandler for CompetingSessionChildElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        request_press_session(self.id, &self.pressed, &self.ends, event, ctx)
    }
}

struct HolderResolutionProbe {
    moves: Arc<AtomicUsize>,
}

impl SessionHandler for HolderResolutionProbe {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let holder = ctx
            .holder_mut::<CompetingSessionChildElement>()
            .expect("mounted session holder must remain resolvable by element id");
        std::hint::black_box(holder.0.id);
        self.moves.fetch_add(1, Ordering::Relaxed);
    }

    fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {}
}

#[test]
fn steady_state_holder_lookup_is_allocation_free() {
    let child_pressed = Arc::new(AtomicBool::new(false));
    let parent_pressed = Arc::new(AtomicBool::new(false));
    let child_ends = Arc::new(Mutex::new(Vec::new()));
    let parent_ends = Arc::new(Mutex::new(Vec::new()));
    let ids = Arc::new(Mutex::new(None));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let ids = Arc::clone(&ids);
        move || {
            Box::new(CompetingSessionView {
                child_pressed: Arc::clone(&child_pressed),
                parent_pressed: Arc::clone(&parent_pressed),
                child_ends: Arc::clone(&child_ends),
                parent_ends: Arc::clone(&parent_ends),
                ids: Arc::clone(&ids),
            })
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let (child_id, _) = ids.lock().unwrap().expect("mounted child id");
    let moves = Arc::new(AtomicUsize::new(0));
    container
        .interaction_state_mut()
        .start_session(PointerSession::cooperative(
            PointerId::mouse_button(MouseButton::Left),
            child_id,
            Point::new(10.0, 10.0),
            Box::new(HolderResolutionProbe {
                moves: Arc::clone(&moves),
            }),
        ));

    // Warm the path and every reusable dispatch buffer before measuring.
    for _ in 0..4 {
        std::hint::black_box(container.route_session_move(20.0, 20.0));
    }
    let before = crate::alloc_counter::AllocSnapshot::current_thread();
    for _ in 0..128 {
        std::hint::black_box(container.route_session_move(20.0, 20.0));
    }
    let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(
        delta.allocs, 0,
        "steady-state session holder lookup must stay on the stack; got {delta:?}",
    );
    assert_eq!(moves.load(Ordering::Relaxed), 132);
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

#[test]
fn nested_target_and_bubble_session_requests_cancel_rejected_owner_once() {
    let child_pressed = Arc::new(AtomicBool::new(false));
    let parent_pressed = Arc::new(AtomicBool::new(false));
    let child_ends = Arc::new(Mutex::new(Vec::new()));
    let parent_ends = Arc::new(Mutex::new(Vec::new()));
    let ids = Arc::new(Mutex::new(None));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let child_pressed = Arc::clone(&child_pressed);
        let parent_pressed = Arc::clone(&parent_pressed);
        let child_ends = Arc::clone(&child_ends);
        let parent_ends = Arc::clone(&parent_ends);
        let ids = Arc::clone(&ids);
        move || {
            Box::new(CompetingSessionView {
                child_pressed: Arc::clone(&child_pressed),
                parent_pressed: Arc::clone(&parent_pressed),
                child_ends: Arc::clone(&child_ends),
                parent_ends: Arc::clone(&parent_ends),
                ids: Arc::clone(&ids),
            })
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let (child_id, parent_id) = ids.lock().unwrap().expect("requester ids");

    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, true, 20.0, 20.0));

    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.holder),
        Some(parent_id),
        "the last request in target/bubble routing order must win",
    );
    assert_ne!(child_id, parent_id);
    assert!(
        !child_pressed.load(Ordering::SeqCst),
        "the rejected target owner must receive cleanup",
    );
    assert!(parent_pressed.load(Ordering::SeqCst));
    assert_eq!(
        child_ends.lock().unwrap().as_slice(),
        &[SessionEndReason::ExternalCancel],
        "the rejected handler must end exactly once",
    );
    assert!(parent_ends.lock().unwrap().is_empty());

    let _ = container.handle_input_outcome(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    assert!(!parent_pressed.load(Ordering::SeqCst));
    assert_eq!(
        parent_ends.lock().unwrap().as_slice(),
        &[SessionEndReason::WindowBlur],
        "only the winning handler becomes active",
    );
}

#[test]
fn raw_pointer_up_cannot_create_ghost_session() {
    let (mut container, ends) = terminal_request_rig(TerminalRequestMode::RawRelease);
    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, true, 20.0, 20.0));
    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, false, 20.0, 20.0));

    assert!(!container.interaction_state().has_session());
    assert_eq!(
        ends.lock().unwrap().as_slice(),
        &[(SessionEndReason::ExternalCancel, Point::new(1.0, 2.0))],
    );
}

#[test]
fn gesture_claimed_pointer_up_cannot_create_ghost_session() {
    let (mut container, ends) = terminal_request_rig(TerminalRequestMode::ClaimedRelease);
    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, true, 20.0, 20.0));
    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, false, 20.0, 20.0));

    assert!(!container.interaction_state().has_session());
    assert_eq!(
        ends.lock().unwrap().as_slice(),
        &[(SessionEndReason::ExternalCancel, Point::new(1.0, 2.0))],
    );
}

#[test]
fn capture_loss_cleanup_cannot_create_ghost_session() {
    let (mut container, ends) = terminal_request_rig(TerminalRequestMode::CaptureLost);
    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, true, 20.0, 20.0));
    assert!(container.interaction_state().captured().is_some());
    let _ = container.handle_input_outcome(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.interaction_state().captured().is_none());
    assert!(!container.interaction_state().has_session());
    assert_eq!(
        ends.lock().unwrap().as_slice(),
        &[(SessionEndReason::ExternalCancel, Point::new(1.0, 2.0))],
    );
}

#[derive(Clone)]
struct EndObservation {
    calls: Arc<Mutex<Vec<(SessionEndReason, Point)>>>,
    invalidation: EventInvalidation,
    layout_target: Option<ElementId>,
}

impl SessionHandler for EndObservation {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        self.calls.lock().unwrap().push((reason, ctx.cursor()));
        ctx.invalidate(self.invalidation);
        if let Some(target) = self.layout_target {
            ctx.invalidate_layout_target(target);
        }
    }
}

fn mouse_button(button: MouseButton, pressed: bool, x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button,
        pressed,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn observed_session(
    routing: SessionRouting,
    holder: ElementId,
    calls: Arc<Mutex<Vec<(SessionEndReason, Point)>>>,
    invalidation: EventInvalidation,
    layout_target: Option<ElementId>,
) -> PointerSession {
    let handler = Box::new(EndObservation {
        calls,
        invalidation,
        layout_target,
    });
    match routing {
        SessionRouting::Exclusive => PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            holder,
            Point::new(1.0, 2.0),
            handler,
        ),
        SessionRouting::Cooperative => PointerSession::cooperative(
            PointerId::mouse_button(MouseButton::Left),
            holder,
            Point::new(1.0, 2.0),
            handler,
        ),
    }
}

fn promote_for_test(
    container: &mut ViewContainer,
    mut session: PointerSession,
) -> Option<EventOutcome> {
    if container.reconciler().root().is_none() {
        container.resize(Size::new(100.0, 100.0));
        container.rebuild();
        container.layout();
    }
    let requester = container
        .reconciler()
        .root()
        .expect("test requester must be mounted")
        .element_id();
    session.holder = requester;
    container.begin_session_request_scope(true);
    assert!(
        container
            .session_request_writer(true)
            .expect("live test election scope")
            .bind_to(requester)
            .request(session),
    );
    container.finish_session_request_scope(EventTimestamp::now())
}

#[test]
fn host_cancels_unauthorized_session_holder_before_promotion() {
    let mut container = test_container();
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let requester = container
        .reconciler()
        .root()
        .expect("mounted requester")
        .element_id();
    let forged_holder = ElementId::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let session = observed_session(
        SessionRouting::Exclusive,
        forged_holder,
        Arc::clone(&calls),
        EventInvalidation::NONE,
        None,
    );

    container.begin_session_request_scope(true);
    assert!(
        container
            .session_request_writer(true)
            .expect("live election")
            .bind_to(requester)
            .request(session),
        "the generation-bound transport accepts the request for host validation",
    );
    let outcome = container.finish_session_request_scope(EventTimestamp::now());

    assert!(outcome.is_some_and(|outcome| outcome.is_handled()));
    assert!(
        !container.interaction_state().has_session(),
        "an unknown/sibling/descendant holder must never win ownership",
    );
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::ExternalCancel, Point::new(1.0, 2.0))],
        "an unauthorized request must receive exactly one terminal cleanup",
    );
}

#[test]
fn rebuild_request_immediately_externally_cancels_the_matching_session_once() {
    let cancel = Observable::new(false);
    let watched = cancel.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                Box::new(RebuildSessionCancellationProbe {
                    cancel_session: ctx.read(&watched),
                })
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let holder = rebuild_cancellation_probe_id(container.reconciler().root().unwrap())
        .expect("mounted cancellation probe");
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Exclusive,
            holder,
            Arc::clone(&calls),
            EventInvalidation::NONE,
            None,
        ));

    cancel.set(true);
    assert!(container.rebuild());

    assert!(container.interaction_state().current_session().is_none());
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::ExternalCancel, Point::new(1.0, 2.0))],
        "the rebuild request must deliver exactly one terminal callback",
    );
    assert!(!container.rebuild());
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn post_layout_validation_cancels_a_session_pruned_by_dynamic_ancestor_policy() {
    let allows_hits = Observable::new(true);
    let watched = allows_hits.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                Box::new(
                    RebuildSessionCancellationProbe {
                        cancel_session: false,
                    }
                    .allows_hit_testing(ctx.read(&watched)),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let holder = rebuild_cancellation_probe_id(container.reconciler().root().unwrap())
        .expect("descendant session holder is mounted");
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Exclusive,
            holder,
            Arc::clone(&calls),
            EventInvalidation::NONE,
            None,
        ));

    allows_hits.set(false);
    assert!(container.rebuild());
    container.layout();

    assert!(container.interaction_state().current_session().is_none());
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::ExternalCancel, Point::new(1.0, 2.0))],
        "an ancestor that prunes the holder subtree must trigger one terminal cancellation",
    );
    container.layout();
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn rebuild_cancel_resolves_the_current_holder_after_pending_layout() {
    let cancel = Observable::new(false);
    let watched = cancel.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                Box::new(CurrentHolderCancellationProbe {
                    cancel_session: ctx.read(&watched),
                })
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let holder = current_holder_cancellation_probe(container.reconciler().root().unwrap())
        .expect("mounted current-holder cancellation probe")
        .id;
    let reasons = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            holder,
            Point::new(1.0, 2.0),
            Box::new(ClearCurrentHolderOnCancel {
                reasons: Arc::clone(&reasons),
            }),
        ));

    cancel.set(true);
    assert!(container.rebuild(), "the cancellation frame must reconcile");

    assert!(container.interaction_state().current_session().is_none());
    assert_eq!(
        reasons.lock().unwrap().as_slice(),
        &[SessionEndReason::ExternalCancel],
        "rebuild cancellation must deliver exactly one terminal callback",
    );
    assert!(
        !current_holder_cancellation_probe(container.reconciler().root().unwrap())
            .expect("the retained holder must remain current")
            .active,
        "ExternalCancel must resolve and clear state on the current holder",
    );
}

#[test]
fn post_layout_session_validation_walks_only_the_verified_holder_path() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| deep_wide_session_probe_view());
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let holder = rebuild_cancellation_probe_id(container.reconciler().root().unwrap())
        .expect("deep cancellation probe is mounted");
    let holder_path_len = container
        .path_for_id(holder)
        .expect("routing census contains the deep holder")
        .len();
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Exclusive,
            holder,
            Arc::new(Mutex::new(Vec::new())),
            EventInvalidation::NONE,
            None,
        ));
    let before = container.session_validation_path_visits();

    container.resize(Size::new(101.0, 100.0));
    container.layout();

    assert_eq!(
        container.session_validation_path_visits() - before,
        (holder_path_len + 1) as u64,
        "session validation must follow the indexed path, not scan 512 siblings",
    );
    assert!(container.interaction_state().current_session().is_some());
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

#[test]
fn host_authorizes_current_handlers_verified_ancestor_as_session_holder() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(HStack::new((
            Button::text("Requester"),
            Button::text("Sibling"),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 100.0));
    container.rebuild();
    container.layout();
    let root = container.reconciler().root().expect("overlay host");
    let holder = root.children()[0].element_id();
    let requester = root.children()[0].children()[0].element_id();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let session = observed_session(
        SessionRouting::Exclusive,
        holder,
        Arc::clone(&calls),
        EventInvalidation::NONE,
        None,
    );

    container.begin_session_request_scope(true);
    assert!(
        container
            .session_request_writer(true)
            .expect("live election")
            .bind_to(requester)
            .request(session),
    );
    let _ = container.finish_session_request_scope(EventTimestamp::now());

    let active = container
        .interaction_state()
        .current_session()
        .expect("verified ancestor holder must win ownership");
    assert_eq!(active.holder, holder);
    assert_eq!(
        active.layout_source(),
        requester,
        "scoped-layout provenance must remain the privately bound requester",
    );
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn elected_session_installation_is_not_debug_only() {
    let mut container = test_container();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let session = observed_session(
        SessionRouting::Exclusive,
        ElementId::new(),
        Arc::clone(&calls),
        EventInvalidation::NONE,
        None,
    );
    let expected_id = session.id;

    let _ = promote_for_test(&mut container, session);

    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(expected_id),
        "election promotion must install the winner in debug and optimized builds",
    );
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn matching_release_returns_session_end_layout_target() {
    let mut container = test_container();
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let target = container
        .reconciler()
        .root()
        .expect("mounted session target")
        .element_id();
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Exclusive,
            target,
            Arc::clone(&calls),
            EventInvalidation::LAYOUT,
            Some(target),
        ));

    let outcome =
        container.handle_input_outcome(mouse_button(MouseButton::Left, false, 73.0, 91.0));

    assert!(outcome.is_handled());
    assert!(outcome.needs_layout());
    assert_eq!(outcome.layout_target, Some(target));
    assert!(!container.needs_full_relayout);
    assert!(!container.interaction_state().has_session());
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::PointerUp, Point::new(73.0, 91.0))],
        "on_end must run once with the release event's actual coordinates",
    );
}

#[test]
fn nonmatching_release_preserves_session() {
    let mut container = test_container();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let session = observed_session(
        SessionRouting::Exclusive,
        ElementId::new(),
        Arc::clone(&calls),
        EventInvalidation::NONE,
        None,
    );
    let session_id = session.id;
    container.interaction_state_mut().start_session(session);

    let _ = container.handle_input_outcome(mouse_button(MouseButton::Right, false, 20.0, 30.0));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(session_id),
    );
    assert!(calls.lock().unwrap().is_empty());

    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, false, 40.0, 50.0));
    assert!(!container.interaction_state().has_session());
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn window_blur_always_ends_session_and_surfaces_outcome() {
    let mut container = test_container();
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let target = container
        .reconciler()
        .root()
        .expect("mounted session target")
        .element_id();
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            target,
            Arc::clone(&calls),
            EventInvalidation::LAYOUT,
            Some(target),
        ));

    let outcome = container.handle_input_outcome(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    assert!(outcome.is_handled());
    assert!(outcome.needs_layout());
    assert_eq!(outcome.layout_target, Some(target));
    assert!(!container.interaction_state().has_session());
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::WindowBlur, Point::new(1.0, 2.0))],
    );
}

#[test]
fn window_blur_rejects_stale_context_reused_during_end_cleanup() {
    let mut container = test_container();
    let mut request_scope = crate::interaction::SessionRequestTestHarness::election();
    let context_id = ElementId::new();
    let stale_context = request_scope.context(EventPhase::Target, context_id, Some(context_id));
    assert!(request_scope.drain().is_empty());
    let nested_calls = Arc::new(Mutex::new(Vec::new()));
    let accepted = Arc::new(AtomicBool::new(true));
    container
        .interaction_state_mut()
        .start_session(PointerSession::cooperative(
            PointerId::mouse_button(MouseButton::Left),
            ElementId::new(),
            Point::ZERO,
            Box::new(StaleContextRequestOnEnd {
                stale_context,
                nested_calls: Arc::clone(&nested_calls),
                accepted: Arc::clone(&accepted),
                request_end_on_move: false,
            }),
        ));

    let _ = container.handle_input_outcome(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    assert!(
        !container.interaction_state().has_session(),
        "window blur must remain a terminal ownership boundary",
    );
    assert!(
        !accepted.load(Ordering::SeqCst),
        "a context retained past its dispatch generation must not enqueue ownership",
    );
    assert!(nested_calls.lock().unwrap().is_empty());
}

#[test]
fn handler_requested_end_cannot_reuse_stale_context_for_ghost_session() {
    let mut container = test_container();
    let mut request_scope = crate::interaction::SessionRequestTestHarness::election();
    let context_id = ElementId::new();
    let stale_context = request_scope.context(EventPhase::Target, context_id, Some(context_id));
    assert!(request_scope.drain().is_empty());
    let nested_calls = Arc::new(Mutex::new(Vec::new()));
    let accepted = Arc::new(AtomicBool::new(true));
    container
        .interaction_state_mut()
        .start_session(PointerSession::cooperative(
            PointerId::mouse_button(MouseButton::Left),
            ElementId::new(),
            Point::ZERO,
            Box::new(StaleContextRequestOnEnd {
                stale_context,
                nested_calls: Arc::clone(&nested_calls),
                accepted: Arc::clone(&accepted),
                request_end_on_move: true,
            }),
        ));

    let _ = container.handle_input_outcome(InputEvent::MouseMoved {
        x: 15.0,
        y: 25.0,
        timestamp: EventTimestamp::now(),
    });

    assert!(!container.interaction_state().has_session());
    assert!(!accepted.load(Ordering::SeqCst));
    assert!(nested_calls.lock().unwrap().is_empty());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventSessionEndRequester {
    Root,
    FirstChild,
    FirstChildWithRootBubble,
}

#[derive(Clone)]
struct EventSessionEndView {
    requester: EventSessionEndRequester,
    ids: Arc<Mutex<Option<(ElementId, ElementId, ElementId)>>>,
}

struct EventSessionEndRoot {
    id: ElementId,
    request_end: bool,
    focusable: bool,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

struct EventSessionEndChild {
    id: ElementId,
    request_end: bool,
    focusable: bool,
    dirty: DirtyFlags,
}

impl View for EventSessionEndView {
    type Element = EventSessionEndRoot;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let root = ElementId::new();
        let first = ElementId::new();
        let second = ElementId::new();
        *self.ids.lock().unwrap() = Some((root, first, second));
        EventSessionEndRoot {
            id: root,
            request_end: matches!(
                self.requester,
                EventSessionEndRequester::Root | EventSessionEndRequester::FirstChildWithRootBubble
            ),
            focusable: self.requester == EventSessionEndRequester::Root,
            children: vec![
                ElementNode::new(EventSessionEndChild {
                    id: first,
                    request_end: matches!(
                        self.requester,
                        EventSessionEndRequester::FirstChild
                            | EventSessionEndRequester::FirstChildWithRootBubble
                    ),
                    focusable: matches!(
                        self.requester,
                        EventSessionEndRequester::FirstChild
                            | EventSessionEndRequester::FirstChildWithRootBubble
                    ),
                    dirty: DirtyFlags::needs_rebuild(),
                }),
                ElementNode::new(EventSessionEndChild {
                    id: second,
                    request_end: false,
                    focusable: false,
                    dirty: DirtyFlags::needs_rebuild(),
                }),
            ],
            child_bounds: Vec::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

fn event_session_end_outcome(
    event: &InputEvent,
    ctx: &EventContext,
    request_end: bool,
) -> EventOutcome {
    if request_end && matches!(event, InputEvent::Keyboard { .. }) {
        EventOutcome::end_pointer_session_current(ctx)
            .with_invalidation(EventInvalidation::ACCESSIBILITY)
    } else {
        EventOutcome::ignored()
    }
}

impl Element for EventSessionEndRoot {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let available = constraints.max;
        let child_constraints =
            BoxConstraints::tight(Size::new(available.width / 2.0, available.height));
        self.child_bounds.clear();
        for (index, child) in self.children.iter_mut().enumerate() {
            let size = ctx.layout_child(child, child_constraints, true);
            self.child_bounds
                .push(Rect::new(Point::new(index as f32 * size.width, 0.0), size));
        }
        constraints.constrain(available)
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        self.focusable.then_some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        if self.focusable { Some(self) } else { None }
    }
}

impl EventHandler for EventSessionEndRoot {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        event_session_end_outcome(event, ctx, self.request_end)
    }

    fn on_bubble(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        event_session_end_outcome(event, ctx, self.request_end)
    }
}

impl Focusable for EventSessionEndRoot {
    fn focus_behavior(&self) -> crate::interaction::FocusBehavior {
        crate::interaction::FocusBehavior::focusable()
    }
}

impl Element for EventSessionEndChild {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.max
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

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        self.focusable.then_some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        if self.focusable { Some(self) } else { None }
    }
}

impl EventHandler for EventSessionEndChild {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        event_session_end_outcome(event, ctx, self.request_end)
    }
}

impl Focusable for EventSessionEndChild {
    fn focus_behavior(&self) -> crate::interaction::FocusBehavior {
        crate::interaction::FocusBehavior::focusable()
    }
}

fn keyboard_event_session_end_rig(
    requester: EventSessionEndRequester,
) -> (ViewContainer, (ElementId, ElementId, ElementId)) {
    let ids = Arc::new(Mutex::new(None));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let ids = Arc::clone(&ids);
        move || {
            Box::new(EventSessionEndView {
                requester,
                ids: Arc::clone(&ids),
            })
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let mounted_ids = ids.lock().unwrap().expect("mounted event-session-end ids");

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Tab),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    });
    let requester_id = match requester {
        EventSessionEndRequester::Root => mounted_ids.0,
        EventSessionEndRequester::FirstChild
        | EventSessionEndRequester::FirstChildWithRootBubble => mounted_ids.1,
    };
    assert_eq!(container.interaction_state().focused(), Some(requester_id));
    (container, mounted_ids)
}

fn non_tab_key() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::ArrowDown),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn public_event_context_identity_cannot_authenticate_session_end() {
    let forged = ElementId::new();
    let ctx = EventContext::new(EventPhase::Target, forged).with_current(forged);

    let outcome = EventOutcome::end_pointer_session_current(&ctx);

    assert!(outcome.is_ignored());
    assert!(!outcome.pointer_session_end_requested);
}

#[test]
fn holder_keyboard_outcome_ends_session_once_and_preserves_end_work() {
    let (mut container, (_root, holder, _sibling)) =
        keyboard_event_session_end_rig(EventSessionEndRequester::FirstChild);
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            holder,
            Arc::clone(&calls),
            EventInvalidation::LAYOUT,
            Some(holder),
        ));

    let outcome = container.handle_input_outcome(non_tab_key());

    assert!(!container.interaction_state().has_session());
    assert!(outcome.needs_layout());
    assert!(outcome.needs_accessibility());
    assert_eq!(outcome.layout_target, Some(holder));
    assert!(!container.needs_full_relayout);
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::HandlerRequested, Point::new(1.0, 2.0))],
    );

    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, false, 10.0, 20.0));
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "later pointer-up cannot redeliver terminal cleanup",
    );
}

#[test]
fn descendant_requester_may_end_ancestor_holder_session() {
    let (mut container, (holder, _requester, _sibling)) =
        keyboard_event_session_end_rig(EventSessionEndRequester::FirstChild);
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            holder,
            Arc::clone(&calls),
            EventInvalidation::NONE,
            None,
        ));

    let _ = container.handle_input_outcome(non_tab_key());

    assert!(!container.interaction_state().has_session());
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::HandlerRequested, Point::new(1.0, 2.0))],
        "the same descendant-to-ancestor relationship accepted by session election is authorized",
    );
}

#[test]
fn later_unauthorized_bubble_request_cannot_suppress_holder_end_request() {
    let (mut container, (_root, holder, _sibling)) =
        keyboard_event_session_end_rig(EventSessionEndRequester::FirstChildWithRootBubble);
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            holder,
            Arc::clone(&calls),
            EventInvalidation::NONE,
            None,
        ));

    let _ = container.handle_input_outcome(non_tab_key());

    assert!(!container.interaction_state().has_session());
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::HandlerRequested, Point::new(1.0, 2.0))],
        "all phase requests must be retained so a later unauthorized ancestor cannot overwrite the holder's request",
    );
}

#[test]
fn ancestor_requester_cannot_end_descendant_holder_session() {
    let (mut container, (_requester, holder, _sibling)) =
        keyboard_event_session_end_rig(EventSessionEndRequester::Root);
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            holder,
            Arc::clone(&calls),
            EventInvalidation::NONE,
            None,
        ));
    let session_id = container.interaction_state().current_session().unwrap().id;

    let _ = container.handle_input_outcome(non_tab_key());

    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(session_id),
        "an ancestor cannot terminate interaction state owned by its descendant",
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn unrelated_requester_cannot_end_sibling_holder_session() {
    let (mut container, (_root, _requester, holder)) =
        keyboard_event_session_end_rig(EventSessionEndRequester::FirstChild);
    let calls = Arc::new(Mutex::new(Vec::new()));
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            holder,
            Arc::clone(&calls),
            EventInvalidation::NONE,
            None,
        ));
    let session_id = container.interaction_state().current_session().unwrap().id;

    let _ = container.handle_input_outcome(non_tab_key());

    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(session_id),
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn captured_cooperative_session_merges_end_outcome_and_releases_capture() {
    let releases = Arc::new(AtomicUsize::new(0));
    let releases_for_factory = Arc::clone(&releases);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(CapturedReleaseProbe {
            releases: Arc::clone(&releases_for_factory),
        })
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let holder = container
        .reconciler
        .root()
        .expect("probe root")
        .element_id();
    let target = ElementId::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    container.interaction_state_mut().request_capture(holder);
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            holder,
            Arc::clone(&calls),
            EventInvalidation::LAYOUT,
            Some(target),
        ));

    let outcome =
        container.handle_input_outcome(mouse_button(MouseButton::Left, false, 44.0, 55.0));

    assert_eq!(releases.load(Ordering::SeqCst), 1);
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(outcome.needs_layout());
    assert_eq!(outcome.layout_target, Some(target));
    assert!(outcome.needs_redraw());
    assert!(container.interaction_state().captured().is_none());
}

#[test]
fn exclusive_capture_is_repaired_before_matching_release() {
    let releases = Arc::new(AtomicUsize::new(0));
    let releases_for_factory = Arc::clone(&releases);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(CapturedReleaseProbe {
            releases: Arc::clone(&releases_for_factory),
        })
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let holder = container
        .reconciler
        .root()
        .expect("probe root")
        .element_id();
    let target = ElementId::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    container.interaction_state_mut().request_capture(holder);
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Exclusive,
            holder,
            Arc::clone(&calls),
            EventInvalidation::LAYOUT,
            Some(target),
        ));

    let outcome =
        container.handle_input_outcome(mouse_button(MouseButton::Left, false, 61.0, 72.0));

    assert!(outcome.is_handled());
    assert_eq!(outcome.layout_target, Some(target));
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        releases.load(Ordering::SeqCst),
        0,
        "the matching release belongs only to the exclusive session",
    );
    assert!(container.interaction_state().current_session().is_none());
    assert!(
        container.interaction_state().captured().is_none(),
        "exclusive capture must be repaired before terminal routing",
    );
}

#[test]
fn exclusive_session_promotion_resets_gesture_state() {
    let releases = Arc::new(AtomicUsize::new(0));
    let releases_for_factory = Arc::clone(&releases);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(CapturedReleaseProbe {
            releases: Arc::clone(&releases_for_factory),
        })
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();

    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, true, 10.0, 10.0));
    assert!(container.gesture_arena.has_active_press());
    assert!(container.gesture_target.is_some());

    let calls = Arc::new(Mutex::new(Vec::new()));
    let _ = promote_for_test(
        &mut container,
        observed_session(
            SessionRouting::Exclusive,
            ElementId::new(),
            calls,
            EventInvalidation::NONE,
            None,
        ),
    );

    assert!(!container.gesture_arena.has_active_press());
    assert!(container.gesture_target.is_none());
    assert!(container.long_press_deadline_armed.is_none());
    assert!(container.long_press_timer.is_none());
    assert!(container.interaction_state().captured().is_none());
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.routing),
        Some(SessionRouting::Exclusive),
    );
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

#[test]
fn exclusive_promotion_cancels_session_requested_by_gesture_cleanup() {
    let nested_calls = Arc::new(Mutex::new(Vec::new()));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let nested_calls = Arc::clone(&nested_calls);
        move || {
            Box::new(CancelRequestProbe {
                nested_calls: Arc::clone(&nested_calls),
            })
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, true, 10.0, 10.0));
    assert!(container.gesture_arena.has_active_press());

    let incoming = observed_session(
        SessionRouting::Exclusive,
        ElementId::new(),
        Arc::new(Mutex::new(Vec::new())),
        EventInvalidation::NONE,
        None,
    );
    let incoming_id = incoming.id;
    let _ = promote_for_test(&mut container, incoming);

    assert_eq!(
        nested_calls.lock().unwrap().as_slice(),
        &[(SessionEndReason::ExternalCancel, Point::new(1.0, 2.0))],
        "the cancellation callback's non-electing request must end exactly once",
    );
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(incoming_id),
    );
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

#[test]
fn deadline_long_press_promotes_requested_session_before_pump_returns() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let calls = Arc::clone(&calls);
        move || {
            Box::new(CancelRequestProbe {
                nested_calls: Arc::clone(&calls),
            })
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let _ = container.handle_input_outcome(mouse_button(MouseButton::Left, true, 10.0, 10.0));
    container.set_animation_time(std::time::Instant::now() + std::time::Duration::from_secs(1));

    container.pump_long_press_deadline();

    assert!(
        container.interaction_state().has_session(),
        "a deadline-fired LongPress is an explicit ownership election scope",
    );
    assert!(calls.lock().unwrap().is_empty());
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

#[test]
fn promotion_externally_cancels_displaced_session_and_applies_its_outcome() {
    let mut container = test_container();
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let old_calls = Arc::new(Mutex::new(Vec::new()));
    let target = container
        .reconciler()
        .root()
        .expect("mounted displaced-session target")
        .element_id();
    container
        .interaction_state_mut()
        .start_session(observed_session(
            SessionRouting::Cooperative,
            target,
            Arc::clone(&old_calls),
            EventInvalidation::LAYOUT,
            Some(target),
        ));
    let outcome = promote_for_test(
        &mut container,
        observed_session(
            SessionRouting::Exclusive,
            ElementId::new(),
            Arc::new(Mutex::new(Vec::new())),
            EventInvalidation::NONE,
            None,
        ),
    )
    .expect("displaced on_end outcome must be surfaced");

    assert_eq!(old_calls.lock().unwrap().len(), 1);
    assert_eq!(
        old_calls.lock().unwrap()[0].0,
        SessionEndReason::ExternalCancel
    );
    assert!(outcome.needs_layout());
    assert_eq!(outcome.layout_target, Some(target));
    assert!(container.needs_layout());
    assert!(!container.needs_full_relayout);
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

struct StaleContextRequestOnEnd {
    stale_context: EventContext,
    nested_calls: Arc<Mutex<Vec<(SessionEndReason, Point)>>>,
    accepted: Arc<AtomicBool>,
    request_end_on_move: bool,
}

struct LiveContextEndRequestOnEnd {
    context: EventContext,
    accepted: Arc<AtomicBool>,
}

impl SessionHandler for LiveContextEndRequestOnEnd {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        self.accepted.store(
            EventOutcome::end_pointer_session_current(&self.context).is_handled(),
            Ordering::SeqCst,
        );
    }
}

impl SessionHandler for StaleContextRequestOnEnd {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        if self.request_end_on_move {
            ctx.request_end();
        }
    }

    fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        let accepted = self.stale_context.request_session(observed_session(
            SessionRouting::Cooperative,
            ElementId::new(),
            Arc::clone(&self.nested_calls),
            EventInvalidation::NONE,
            None,
        ));
        self.accepted.store(accepted, Ordering::SeqCst);
    }
}

#[test]
fn terminal_callback_end_request_is_discarded_before_scope_close() {
    let mut container = test_container();
    container.resize(Size::new(100.0, 100.0));
    container.rebuild();
    container.layout();
    let requester = container
        .reconciler()
        .root()
        .expect("mounted request owner")
        .element_id();
    container.begin_session_request_scope(true);
    let context = EventContext::new(EventPhase::Target, requester)
        .with_current(requester)
        .with_session_requests(container.session_request_writer(true));
    let accepted = Arc::new(AtomicBool::new(false));
    assert!(context.request_session(PointerSession::cooperative(
        PointerId::mouse_button(MouseButton::Left),
        requester,
        Point::ZERO,
        Box::new(LiveContextEndRequestOnEnd {
            context: context.clone(),
            accepted: Arc::clone(&accepted),
        }),
    )));
    let winner = observed_session(
        SessionRouting::Cooperative,
        requester,
        Arc::new(Mutex::new(Vec::new())),
        EventInvalidation::NONE,
        None,
    );
    let winner_id = winner.id;
    assert!(context.request_session(winner));

    let _ = container.finish_session_request_scope(EventTimestamp::now());

    assert!(
        accepted.load(Ordering::SeqCst),
        "the losing session's live-generation context must reproduce the cleanup enqueue",
    );
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(winner_id),
        "a terminal callback cannot use an end request to kill the newly elected winner",
    );

    container.begin_session_request_scope(false);
    assert!(
        container
            .finish_session_request_scope(EventTimestamp::now())
            .is_none(),
        "terminal cleanup must leave the next dispatch generation empty and usable",
    );
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

#[test]
fn promotion_rejects_stale_context_reused_by_displaced_handler() {
    let mut container = test_container();
    let mut request_scope = crate::interaction::SessionRequestTestHarness::election();
    let context_id = ElementId::new();
    let stale_context = request_scope.context(EventPhase::Target, context_id, Some(context_id));
    assert!(request_scope.drain().is_empty());
    let nested_calls = Arc::new(Mutex::new(Vec::new()));
    let accepted = Arc::new(AtomicBool::new(true));
    container
        .interaction_state_mut()
        .start_session(PointerSession::cooperative(
            PointerId::mouse_button(MouseButton::Left),
            ElementId::new(),
            Point::ZERO,
            Box::new(StaleContextRequestOnEnd {
                stale_context,
                nested_calls: Arc::clone(&nested_calls),
                accepted: Arc::clone(&accepted),
                request_end_on_move: false,
            }),
        ));
    let incoming = observed_session(
        SessionRouting::Exclusive,
        ElementId::new(),
        Arc::new(Mutex::new(Vec::new())),
        EventInvalidation::NONE,
        None,
    );
    let incoming_id = incoming.id;
    let _ = promote_for_test(&mut container, incoming);

    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(incoming_id),
        "the original incoming request must win the ownership election",
    );
    assert!(
        !accepted.load(Ordering::SeqCst),
        "a displaced handler cannot reacquire ownership with a stale context",
    );
    assert!(nested_calls.lock().unwrap().is_empty());
    let _ = container.end_active_session(SessionEndReason::ExternalCancel, None);
}

#[test]
fn move_layout_target_survives_paint_only_end_callback() {
    let (outcome, move_target, _) =
        ending_session_outcome(EventInvalidation::LAYOUT, EventInvalidation::PAINT);

    assert!(outcome.needs_layout());
    assert_eq!(
        outcome.layout_target,
        Some(move_target),
        "paint-only on_end metadata must not erase on_move's layout target",
    );
}

#[test]
fn end_layout_target_wins_when_move_callback_is_paint_only() {
    let (outcome, _, end_target) =
        ending_session_outcome(EventInvalidation::PAINT, EventInvalidation::LAYOUT);

    assert!(outcome.needs_layout());
    assert_eq!(
        outcome.layout_target,
        Some(end_target),
        "paint-only on_move metadata must not erase on_end's layout target",
    );
}
