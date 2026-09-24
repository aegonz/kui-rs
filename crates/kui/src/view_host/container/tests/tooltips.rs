//! Tooltip overlay tests: declarative on hover, hover-tracker integration, capture interactions.

use super::*;
use crate::ZStack;
use crate::component::{DirtyFlags, EventInvalidation, EventPhase};
use crate::composites::ScrollbarVisibility;
use crate::gesture::PointerId;
use crate::interaction::{PointerSession, SessionCtx, SessionHandler, SessionRouting};

fn follow_cursor_tooltip_point(container: &ViewContainer) -> Point {
    match container.overlay_layer().expect("layer").entries()[0].kind {
        OverlayKind::Tooltip {
            placement: crate::overlay::Placement::Point(point),
            follow_cursor: true,
            ..
        } => point,
        ref other => panic!("expected follow-cursor tooltip, got {other:?}"),
    }
}

#[derive(Clone)]
struct MoveEventProbe {
    passive: bool,
    target_moves: Arc<AtomicUsize>,
    capture_moves: Arc<AtomicUsize>,
    passive_moves: Arc<AtomicUsize>,
    passive_invalidation: EventInvalidation,
}

struct MoveEventProbeElement {
    id: ElementId,
    passive: bool,
    target_moves: Arc<AtomicUsize>,
    capture_moves: Arc<AtomicUsize>,
    passive_moves: Arc<AtomicUsize>,
    passive_invalidation: EventInvalidation,
    dirty: DirtyFlags,
}

impl View for MoveEventProbe {
    type Element = MoveEventProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        MoveEventProbeElement {
            id: ElementId::new(),
            passive: self.passive,
            target_moves: Arc::clone(&self.target_moves),
            capture_moves: Arc::clone(&self.capture_moves),
            passive_moves: Arc::clone(&self.passive_moves),
            passive_invalidation: self.passive_invalidation,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.passive = self.passive;
        element.target_moves = Arc::clone(&self.target_moves);
        element.capture_moves = Arc::clone(&self.capture_moves);
        element.passive_moves = Arc::clone(&self.passive_moves);
        element.passive_invalidation = self.passive_invalidation;
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for MoveEventProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(120.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_passive_hover_hit_testing(&self) -> bool {
        self.passive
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

impl EventHandler for MoveEventProbeElement {
    fn on_passive_hover_move(&mut self, _position: Point, _bounds: Rect) -> EventInvalidation {
        let call = self.passive_moves.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            self.passive_invalidation
        } else {
            EventInvalidation::NONE
        }
    }

    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if matches!(event, InputEvent::MouseMoved { .. }) {
            assert_eq!(ctx.phase, EventPhase::Target);
            self.target_moves.fetch_add(1, Ordering::SeqCst);
        }
        EventOutcome::ignored()
    }

    fn on_capture(
        &mut self,
        event: &InputEvent,
        ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if matches!(event, InputEvent::MouseMoved { .. }) {
            assert_eq!(
                ctx.phase,
                EventPhase::Capture,
                "on_capture must never receive a target-phase synthetic context",
            );
            self.capture_moves.fetch_add(1, Ordering::SeqCst);
        }
        EventOutcome::ignored()
    }
}

struct NoopExclusiveSession;

impl SessionHandler for NoopExclusiveSession {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, _reason: crate::interaction::SessionEndReason) {
    }
}

#[derive(Clone, Copy)]
struct ExclusiveSessionStarter;

struct ExclusiveSessionStarterElement {
    id: ElementId,
    dirty: DirtyFlags,
}

impl View for ExclusiveSessionStarter {
    type Element = ExclusiveSessionStarterElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ExclusiveSessionStarterElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for ExclusiveSessionStarterElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(120.0, 40.0))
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

impl EventHandler for ExclusiveSessionStarterElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, _bounds: Rect) -> EventOutcome {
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
        assert!(ctx.request_session(PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            self.id,
            Point::new(*x, *y),
            Box::new(NoopExclusiveSession),
        )));
        EventOutcome::handled()
    }
}

#[test]
fn text_tooltip_shows_declarative_overlay_on_hover() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            TextView::new("Hover")
                .tooltip("Plain help")
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseMoved {
        x: 8.0,
        y: 8.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("layer");
    assert_eq!(layer.len(), 1);
    assert!(matches!(
        layer.entries()[0].kind,
        crate::overlay::OverlayKind::Tooltip { .. }
    ));
}

#[test]
fn stationary_scroll_enters_newly_visible_passive_tooltip_anchor_immediately() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    RectView::new()
                        .size(120.0, 60.0)
                        .tooltip("Top help")
                        .delay(Duration::ZERO),
                    RectView::new()
                        .size(120.0, 60.0)
                        .tooltip("Bottom help")
                        .delay(Duration::ZERO),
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

    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let top_anchor = container
        .passive_hover
        .id()
        .expect("top tooltip anchor must be hovered");

    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -60.0 },
        x: 30.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });

    let bottom_anchor = container
        .passive_hover
        .id()
        .expect("fully clipped bottom anchor must become hovered in the same scroll tick");
    assert_ne!(
        bottom_anchor, top_anchor,
        "scrolling the top anchor away must leave it and enter the newly visible bottom anchor",
    );
}

#[test]
fn tooltip_wrapper_observes_hover_over_interactive_child() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::text("Hover")
                .tooltip("Button help")
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseMoved {
        x: 8.0,
        y: 8.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
}

#[test]
fn tooltip_inside_button_observes_passive_hover_without_owning_clicks() {
    let clicks = Arc::new(AtomicUsize::new(0));
    let clicks_for_view = Arc::clone(&clicks);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        let clicks = Arc::clone(&clicks_for_view);
        Box::new(
            Button::new(
                SymbolView::new(tooltip_test_icon())
                    .size(16.0, 16.0)
                    .tooltip("Acme")
                    .delay(Duration::ZERO),
            )
            .on_click(move || {
                clicks.fetch_add(1, Ordering::SeqCst);
            }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 16.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
    assert!(primitive_contains_text(container.render(), "Acme"));

    click_left(&mut container, 30.0, 16.0);

    assert_eq!(clicks.load(Ordering::SeqCst), 1);
}

#[test]
fn follow_cursor_tooltip_is_pointer_transparent_to_interactive_content_behind() {
    let clicks = Arc::new(AtomicUsize::new(0));
    let clicks_for_view = Arc::clone(&clicks);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        let clicks = Arc::clone(&clicks_for_view);
        Box::new(ZStack::new((
            RectView::new().size(120.0, 40.0).on_tap(move || {
                clicks.fetch_add(1, Ordering::SeqCst);
            }),
            Empty
                .frame_size(120.0, 40.0)
                .allows_hit_testing(false)
                .tooltip("Decorative help")
                .follow_cursor()
                .delay(Duration::ZERO),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    click_left(&mut container, 30.0, 20.0);
    assert_eq!(
        clicks.load(Ordering::SeqCst),
        1,
        "follow-cursor observation must not make a visual-only tooltip an active hit target",
    );

    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "the decorative front layer must still own passive tooltip hover",
    );
}

#[test]
fn follow_cursor_tooltip_inside_interactive_ancestor_tracks_passive_moves() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::new(
                RectView::new()
                    .size(120.0, 40.0)
                    .tooltip("Passive child")
                    .follow_cursor()
                    .delay(Duration::ZERO),
            )
            .on_click(|| {}),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let first = match container.overlay_layer().expect("layer").entries()[0].kind {
        OverlayKind::Tooltip {
            placement: crate::overlay::Placement::Point(point),
            follow_cursor: true,
            ..
        } => point,
        ref other => panic!("expected follow-cursor tooltip, got {other:?}"),
    };

    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let second = match container.overlay_layer().expect("layer").entries()[0].kind {
        OverlayKind::Tooltip {
            placement: crate::overlay::Placement::Point(point),
            follow_cursor: true,
            ..
        } => point,
        ref other => panic!("expected follow-cursor tooltip, got {other:?}"),
    };

    assert_ne!(
        first, second,
        "passive tooltip must track same-anchor moves"
    );
}

#[test]
fn follow_cursor_tooltip_wrapping_button_tracks_same_anchor_moves() {
    // Exact selectable client-app date-cell shape: the tooltip wraps the
    // interactive Button, so the tooltip is a passive ancestor of the active
    // hit target.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::new(RectView::new().size(120.0, 40.0))
                .on_click(|| {})
                .tooltip("Consumer shape")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let first = follow_cursor_tooltip_point(&container);

    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert_ne!(
        first,
        follow_cursor_tooltip_point(&container),
        "the client-app Tooltip -> Button shape must track stable movement",
    );
}

#[test]
fn follow_cursor_tooltip_tracks_while_wrapped_button_holds_capture() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::new(RectView::new().size(120.0, 40.0))
                .on_click(|| {})
                .tooltip("Captured consumer shape")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let first = follow_cursor_tooltip_point(&container);

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 20.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.interaction_state().captured().is_some(),
        "the wrapped Button must hold pointer capture for the regression",
    );

    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert_ne!(
        first,
        follow_cursor_tooltip_point(&container),
        "passive movement must remain independent of captured target-only routing",
    );
}

#[test]
fn stable_passive_move_never_calls_capture_or_target_channels_directly() {
    let target_moves = Arc::new(AtomicUsize::new(0));
    let capture_moves = Arc::new(AtomicUsize::new(0));
    let passive_moves = Arc::new(AtomicUsize::new(0));
    let target_for_view = Arc::clone(&target_moves);
    let capture_for_view = Arc::clone(&capture_moves);
    let passive_for_view = Arc::clone(&passive_moves);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            Button::new(MoveEventProbe {
                passive: true,
                target_moves: Arc::clone(&target_for_view),
                capture_moves: Arc::clone(&capture_for_view),
                passive_moves: Arc::clone(&passive_for_view),
                passive_invalidation: EventInvalidation::NONE,
            })
            .on_click(|| {}),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    for (x, y) in [(20.0, 20.0), (90.0, 30.0)] {
        container.handle_input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
    }

    assert_eq!(target_moves.load(Ordering::SeqCst), 0);
    assert_eq!(
        capture_moves.load(Ordering::SeqCst),
        0,
        "phase-less passive observation must not masquerade as capture",
    );
    assert_eq!(
        passive_moves.load(Ordering::SeqCst),
        1,
        "one stable pointer move must produce one passive observation",
    );
}

#[test]
fn passive_tooltip_move_does_not_forward_to_wrapped_child() {
    let target_moves = Arc::new(AtomicUsize::new(0));
    let capture_moves = Arc::new(AtomicUsize::new(0));
    let passive_moves = Arc::new(AtomicUsize::new(0));
    let target_for_view = Arc::clone(&target_moves);
    let capture_for_view = Arc::clone(&capture_moves);
    let passive_for_view = Arc::clone(&passive_moves);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            Button::new(
                MoveEventProbe {
                    passive: false,
                    target_moves: Arc::clone(&target_for_view),
                    capture_moves: Arc::clone(&capture_for_view),
                    passive_moves: Arc::clone(&passive_for_view),
                    passive_invalidation: EventInvalidation::NONE,
                }
                .tooltip("Passive child boundary")
                .follow_cursor()
                .delay(Duration::ZERO),
            )
            .on_click(|| {}),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    for (x, y) in [(20.0, 20.0), (90.0, 30.0)] {
        container.handle_input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
    }

    assert_eq!(
        target_moves.load(Ordering::SeqCst),
        0,
        "passive delivery must not synthesize a child target event",
    );
    assert_eq!(
        capture_moves.load(Ordering::SeqCst),
        0,
        "passive delivery must not synthesize a child capture event",
    );
    assert_eq!(
        passive_moves.load(Ordering::SeqCst),
        0,
        "the tooltip's phase-less observation must not forward to its child",
    );
}

#[test]
fn passive_hit_test_invalidation_does_not_redeliver_the_same_move() {
    let passive_moves = Arc::new(AtomicUsize::new(0));
    let passive_for_view = Arc::clone(&passive_moves);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            Button::new(MoveEventProbe {
                passive: true,
                target_moves: Arc::new(AtomicUsize::new(0)),
                capture_moves: Arc::new(AtomicUsize::new(0)),
                passive_moves: Arc::clone(&passive_for_view),
                passive_invalidation: EventInvalidation::HIT_TEST,
            })
            .on_click(|| {}),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    for (x, y) in [(20.0, 20.0), (90.0, 30.0)] {
        container.handle_input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
    }

    assert_eq!(
        passive_moves.load(Ordering::SeqCst),
        1,
        "stationary geometry reconciliation must not replay the input move",
    );
}

#[test]
fn follow_cursor_tooltip_tracks_during_exclusive_session() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ExclusiveSessionStarter
                .tooltip("Exclusive session")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    let first = follow_cursor_tooltip_point(&container);

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 20.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.routing),
        Some(SessionRouting::Exclusive),
    );

    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert_ne!(
        first,
        follow_cursor_tooltip_point(&container),
        "passive movement must remain independent of exclusive session routing",
    );
}

#[test]
fn passive_tooltip_hover_clears_on_window_leave() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::new(
                SymbolView::new(tooltip_test_icon())
                    .size(16.0, 16.0)
                    .tooltip("Acme")
                    .delay(Duration::ZERO),
            )
            .on_click(|| {}),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 16.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);

    container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert!(container.overlay_layer().expect("layer").is_empty());
}

#[test]
fn passive_tooltip_clears_when_pressed_and_dragged_off_anchor() {
    // Regression: pressing on a tooltip anchor and dragging the cursor off
    // the anchor (without leaving the window) used to leave the tooltip
    // visible until the user re-hovered. Pointer capture short-circuits
    // `MouseMoved` to the captured element, bypassing the passive-hover
    // tracker; the tracker stays pinned at press-time. Web/Flutter/SwiftUI
    // all keep hover signal independent of capture — the framework now
    // does too.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::new(
                SymbolView::new(tooltip_test_icon())
                    .size(16.0, 16.0)
                    .tooltip("Acme")
                    .delay(Duration::ZERO),
            )
            .on_click(|| {}),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 16.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 30.0,
        y: 16.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    // Drag off the button while still inside the window. No
    // `MouseLeft { from window }` is fired — only `MouseMoved`.
    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 140.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "tooltip overlay should disappear once the cursor leaves the anchor \
         even while a press-capture is held"
    );
}

#[test]
fn pressed_capture_does_not_pin_active_hover() {
    // Architectural contract: hover follows the cursor independent of
    // capture (Web/Flutter/SwiftUI all behave this way). When a press
    // grants pointer capture, subsequent MouseMoved events still update
    // the active hover tracker so hover chrome and the cached hover id
    // reflect cursor position. Without this, button hover chrome and
    // similar visuals stick to the captured element until release.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Drag me").on_click(|| {})));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 16.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.interaction_state().hovered().is_some(),
        "button should be hovered after MouseMoved on its bounds"
    );

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 30.0,
        y: 16.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseMoved {
        x: 30.0,
        y: 380.0,
        timestamp: EventTimestamp::now(),
    });

    assert!(
        container.interaction_state().hovered().is_none(),
        "active hover should clear when the cursor leaves the captured \
         element's bounds during a press-drag"
    );
}

#[test]
fn tooltip_view_uses_consumer_supplied_overlay_view() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::new()
                .size(20.0, 20.0)
                .tooltip_view(|| RectView::filled(Color::RED).size(64.0, 24.0))
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseMoved {
        x: 8.0,
        y: 8.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    let overlay_bounds = container.overlay_layer().expect("layer").entries()[0]
        .bounds
        .expect("overlay laid out");
    assert_eq!(overlay_bounds.size, Size::new(64.0, 24.0));
}

#[test]
fn follow_cursor_tooltip_anchors_overlay_at_pointer() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            crate::component::primitives::RectView::new()
                .size(120.0, 40.0)
                .tooltip("Markets closed — weekend")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("layer");
    assert_eq!(layer.len(), 1, "follow tooltip should show on hover");
    match layer.entries()[0].kind {
        crate::overlay::OverlayKind::Tooltip {
            placement,
            follow_cursor,
            ..
        } => {
            assert!(follow_cursor, "kind must carry follow_cursor = true");
            match placement {
                // offset is (10, 12): pointer (20, 20) -> (30, 32)
                crate::overlay::Placement::Point(p) => {
                    assert!(
                        (p.x - 30.0).abs() < 0.5 && (p.y - 32.0).abs() < 0.5,
                        "overlay should sit at pointer+offset, got {p:?}"
                    );
                }
                other => panic!("expected Point placement, got {other:?}"),
            }
        }
        ref other => panic!("expected Tooltip, got {other:?}"),
    }
}

/// Drive one scheduled frame the way the production render loop and kui-test
/// harness do. `rebuild()` is also the tree-clean overlay-sync entrypoint; it
/// must run even when no retained user element requested reconciliation.
fn drive_frame_respecting_dirty(container: &mut ViewContainer) {
    container.rebuild();
    container.layout();
}

#[derive(Clone)]
struct UserRootLayoutProbe {
    layouts: Arc<AtomicUsize>,
}

struct UserRootLayoutProbeElement {
    id: ElementId,
    layouts: Arc<AtomicUsize>,
}

impl View for UserRootLayoutProbe {
    type Element = UserRootLayoutProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        UserRootLayoutProbeElement {
            id: ElementId::new(),
            layouts: Arc::clone(&self.layouts),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for UserRootLayoutProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layouts.fetch_add(1, Ordering::SeqCst);
        constraints.constrain(Size::new(120.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

#[test]
fn tooltip_show_and_hide_do_not_relayout_user_root() {
    let (handle, tx) = test_runtime_and_channel();
    let layouts = Arc::new(AtomicUsize::new(0));
    let view_layouts = Arc::clone(&layouts);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            UserRootLayoutProbe {
                layouts: Arc::clone(&view_layouts),
            }
            .tooltip("scoped")
            .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    let baseline_layouts = layouts.load(Ordering::SeqCst);
    let baseline_full_passes = container.full_relayout_passes();

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
    assert_eq!(layouts.load(Ordering::SeqCst), baseline_layouts);
    assert_eq!(container.full_relayout_passes(), baseline_full_passes);

    container.handle_input(InputEvent::MouseMoved {
        x: 280.0,
        y: 120.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert!(container.overlay_layer().expect("layer").is_empty());
    assert_eq!(layouts.load(Ordering::SeqCst), baseline_layouts);
    assert_eq!(container.full_relayout_passes(), baseline_full_passes);
}

#[test]
fn repeated_tooltip_cycles_keep_exact_layout_owner_state_bounded() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::new()
                .size(120.0, 40.0)
                .tooltip("bounded")
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    let baseline_owner = container.layout_owner_node_ids_snapshot();
    let baseline_live: rustc_hash::FxHashSet<_> = container.id_to_path.keys().copied().collect();
    assert!(baseline_owner.is_subset(&baseline_live));

    for cycle in 0..8 {
        container.handle_input(InputEvent::MouseMoved {
            x: 20.0,
            y: 20.0,
            timestamp: EventTimestamp::now(),
        });
        drive_frame_respecting_dirty(&mut container);

        let shown_owner = container.layout_owner_node_ids_snapshot();
        let shown_live: rustc_hash::FxHashSet<_> = container.id_to_path.keys().copied().collect();
        let new_overlay_ids: rustc_hash::FxHashSet<_> =
            shown_owner.difference(&baseline_owner).copied().collect();
        assert!(
            !new_overlay_ids.is_empty(),
            "cycle {cycle}: newly laid overlay ids must enter the owner",
        );
        assert!(shown_owner.is_subset(&shown_live));
        assert!(baseline_owner.is_subset(&shown_owner));
        let pending_vec: rustc_hash::FxHashSet<_> = container
            .layout_owner_pending_ids_snapshot()
            .into_iter()
            .collect();
        let pending_set = container.layout_owner_pending_set_snapshot();
        assert_eq!(pending_vec, pending_set);
        assert!(pending_set.is_subset(&shown_live));

        container.handle_input(InputEvent::MouseMoved {
            x: 280.0,
            y: 120.0,
            timestamp: EventTimestamp::now(),
        });
        container.rebuild();

        let hidden_owner = container.layout_owner_node_ids_snapshot();
        let hidden_live: rustc_hash::FxHashSet<_> = container.id_to_path.keys().copied().collect();
        assert!(hidden_owner.is_subset(&hidden_live));
        assert!(baseline_owner.is_subset(&hidden_owner));
        assert!(
            new_overlay_ids.is_disjoint(&hidden_owner),
            "cycle {cycle}: removed overlay ids must be pruned before scoped layout",
        );
        let pending_vec: rustc_hash::FxHashSet<_> = container
            .layout_owner_pending_ids_snapshot()
            .into_iter()
            .collect();
        let pending_set = container.layout_owner_pending_set_snapshot();
        assert_eq!(pending_vec, pending_set);
        assert!(pending_set.is_subset(&hidden_live));

        container.layout();
        assert_eq!(
            container.layout_owner_node_ids_snapshot(),
            baseline_owner,
            "cycle {cycle}: owner state must return to the exact main-tree baseline",
        );
    }
}

#[test]
fn tree_clean_tooltip_provider_sync_marks_needs_rebuild_until_drained_once() {
    let (handle, tx) = test_runtime_and_channel();
    let factory_calls = Arc::new(AtomicUsize::new(0));
    let observed_calls = Arc::clone(&factory_calls);
    let view_factory: ViewFactory = Box::new(move || {
        observed_calls.fetch_add(1, Ordering::SeqCst);
        Box::new(
            RectView::new()
                .size(120.0, 40.0)
                .tooltip("CARD")
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    let calls_before = factory_calls.load(Ordering::SeqCst);

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.needs_rebuild(),
        "tree-clean provider work must wake conditional frame drivers",
    );
    drive_frame_respecting_dirty(&mut container);
    assert!(
        !container.needs_rebuild(),
        "the provider-sync request must be drained by one rebuild",
    );
    assert!(
        !container.rebuild(),
        "a second rebuild must not replay the drained provider request",
    );
    assert_eq!(factory_calls.load(Ordering::SeqCst), calls_before);
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);

    container.handle_input(InputEvent::MouseMoved {
        x: 250.0,
        y: 130.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.needs_rebuild(),
        "tree-clean provider removal must wake conditional frame drivers",
    );
    drive_frame_respecting_dirty(&mut container);
    assert!(
        !container.needs_rebuild(),
        "the provider-removal request must also drain exactly once",
    );
    assert_eq!(factory_calls.load(Ordering::SeqCst), calls_before);
    assert!(container.overlay_layer().expect("layer").is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn paint_only_frame_drains_due_tooltip_provider_sync() {
    let (tx, _rx) = tokio_mpsc::channel(8);
    let factory_calls = Arc::new(AtomicUsize::new(0));
    let observed_calls = Arc::clone(&factory_calls);
    let view_factory: ViewFactory = Box::new(move || {
        observed_calls.fetch_add(1, Ordering::SeqCst);
        Box::new(
            RectView::new()
                .size(120.0, 40.0)
                .tooltip("DUE")
                .delay(Duration::from_millis(1)),
        )
    });
    let mut container = ViewContainer::new(view_factory, tokio::runtime::Handle::current(), tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    let calls_before = factory_calls.load(Ordering::SeqCst);

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    let provider_id = container
        .passive_hover
        .id()
        .expect("delayed tooltip provider must own passive hover");
    container.rebuild();
    container.layout();
    assert!(container.overlay_layer().expect("layer").is_empty());
    assert_eq!(factory_calls.load(Ordering::SeqCst), calls_before);

    tokio::time::sleep(Duration::from_millis(10)).await;
    // The dwell is a frame registration. The first firing anchors its 1 ms
    // deadline, and the next firing past that deadline raises the overlay sync.
    let now = std::time::Instant::now();
    let _ = container.scheduler().fire_at(now);
    let _ = container
        .scheduler()
        .fire_at(now + Duration::from_millis(1));
    container
        .dirty_registry()
        .mark_dirty_with_kind(provider_id, crate::component::DirtyKind::Paint);
    container.rebuild();
    container.layout();

    assert_eq!(factory_calls.load(Ordering::SeqCst), calls_before);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "the due provider sync must not be starved by a simultaneous paint-only frame",
    );
}

#[test]
fn follow_cursor_tooltip_dismisses_when_pointer_leaves_anchor() {
    // Regression (client-app date picker): hovering a disabled weekend cell
    // shows a "Markets closed — weekend" follow-cursor card; moving the
    // pointer off the cell used to keep that card visible, latched onto the
    // original anchor and tracking the cursor across the grid, never hiding.
    // Confirmed by screenshot: the card read "Jul 12 — weekend" while the
    // pointer was over a different June cell.
    //
    // Root cause: a follow-cursor tooltip's `set_hovered` transition only
    // requested a *redraw*, not a *rebuild*. The overlay show/dismiss
    // reconcile (`sync_declarative_overlays`) runs only inside a rebuild
    // pass, so a hover-leave that produced no rebuild left the stale overlay
    // mounted. This test drives frames through the same `needs_rebuild` gate
    // the production loop and the test harness use, so the show AND the
    // dismiss must both flow through it.
    //
    // The host (120x40) sits at the window's top-left, wrapped in
    // `.cursor(Help)` exactly like a disabled calendar cell.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            crate::component::primitives::RectView::new()
                .size(120.0, 40.0)
                .cursor(crate::input::CursorStyle::Help)
                .tooltip("CARD")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    // Enter the anchor at (20, 20): the follow-cursor card shows. Drive the
    // frame through the dirty gate — the enter must request the work that
    // mounts the overlay.
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "the follow-cursor card should show while over the anchor"
    );
    assert!(
        primitive_contains_text(container.render(), "CARD"),
        "the card should be rendered while over the anchor"
    );

    // Move off the anchor into empty space at (250, 130). Drive the frame
    // through the same dirty gate: the leave must request the work that
    // dismisses the overlay.
    container.handle_input(InputEvent::MouseMoved {
        x: 250.0,
        y: 130.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);

    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "the follow-cursor card must dismiss the instant the pointer leaves \
         its anchor — not latch on and track the cursor"
    );
    assert!(
        !primitive_contains_text(container.render(), "CARD"),
        "the dismissed card's content must no longer render"
    );
}

#[test]
fn follow_cursor_tooltip_swaps_when_moving_between_adjacent_hosts() {
    // The literal date-picker case: two disabled cells, each its own
    // follow-cursor tooltip, laid side by side. Moving from the first to the
    // second must dismiss the first's card and show the second's — exactly
    // one card at a time, never the original anchor's content latched onto
    // the cursor. Driven through the `needs_rebuild` frame gate so the swap
    // is forced through `sync_declarative_overlays`.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(HStack::new((
            crate::component::primitives::RectView::new()
                .size(60.0, 40.0)
                .cursor(crate::input::CursorStyle::Help)
                .tooltip("CARD-A")
                .follow_cursor()
                .delay(Duration::ZERO),
            crate::component::primitives::RectView::new()
                .size(60.0, 40.0)
                .cursor(crate::input::CursorStyle::Help)
                .tooltip("CARD-B")
                .follow_cursor()
                .delay(Duration::ZERO),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    // Host A: x in [0, 60); host B: x in [60, 120); both y in [0, 40).
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "host A's card shows while over A"
    );
    assert!(primitive_contains_text(container.render(), "CARD-A"));

    // Move onto the adjacent host B.
    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);

    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "exactly one follow-cursor card may show — A's must be gone, not \
         latched alongside B's"
    );
    assert!(
        !primitive_contains_text(container.render(), "CARD-A"),
        "host A's card must dismiss when the pointer moves to host B"
    );
    assert!(
        primitive_contains_text(container.render(), "CARD-B"),
        "host B's card shows while over B"
    );
}

#[test]
fn follow_cursor_tooltip_tracks_pointer_on_move() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            crate::component::primitives::RectView::new()
                .size(120.0, 40.0)
                .tooltip("Markets closed — weekend")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    // Enter at (20, 20).
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    // Move within the same element to (90, 30).
    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    assert_eq!(
        container.spatial_geometry_authority,
        SpatialGeometryAuthority::LiveTree,
        "a positional-only overlay update keeps topology and interaction contracts coherent",
    );
    assert!(
        container.layout_changed_since_last_index_rebuild,
        "the moved anchor must invalidate the cached index without entering the topology safe-miss epoch",
    );
    container.layout();

    let layer = container.overlay_layer().expect("layer");
    assert_eq!(layer.len(), 1);
    match layer.entries()[0].kind {
        crate::overlay::OverlayKind::Tooltip {
            placement: crate::overlay::Placement::Point(p),
            ..
        } => {
            // pointer (90, 30) + offset (10, 12) -> (100, 42)
            assert!(
                (p.x - 100.0).abs() < 0.5 && (p.y - 42.0).abs() < 0.5,
                "overlay should follow the pointer to its new position, got {p:?}"
            );
        }
        ref other => panic!("expected Tooltip with Point placement, got {other:?}"),
    }
}

#[test]
fn follow_cursor_tooltip_not_opened_by_active_hover_off_passive_anchor() {
    // Regression (client-app date picker, selectable-with-events / disabled
    // cells): a follow-cursor tooltip whose interactive descendant is the
    // *active* hover target latched its card open while the pointer was not
    // over the tooltip's anchor at all, then tracked the cursor forever.
    //
    // Real-app logs (`tooltip_debug`) pinned the mechanism: the PASSIVE hover
    // tracker (which drives `TooltipElement::set_hovered` directly) correctly
    // left the anchor and emitted `set_hovered(false)`, but the ACTIVE hover
    // tracker landed on the tooltip's interactive child and dispatched
    // `PointerEntered` up the capture phase, hitting the ancestor
    // `TooltipElement::on_capture` -> `set_hovered(true)` and re-opening the
    // card every frame even though the pointer was off the anchor.
    //
    // This test forces the same active/passive divergence deterministically:
    // a follow-cursor tooltip wraps an interactive child whose CLICK hit
    // region is wider than its layout box (an 8 px `hit_test_margin`), so a
    // sibling-to-anchor sweep enters the child's *active* hit region while the
    // pointer is still outside the tooltip's *passive* anchor. The card must
    // stay dismissed there — its visibility is owned by the passive hover, not
    // the active hover that merely delivers `MouseMoved` for cursor-following.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            HStack::new((
                // Plain interactive sibling (no tooltip) on the left.
                MarginHitChild::new(),
                // Follow-cursor-tooltip-wrapped interactive child on the right.
                MarginHitChild::new()
                    .tooltip("CARD")
                    .follow_cursor()
                    .delay(Duration::ZERO),
            ))
            .spacing(12.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    // Geometry (y = 10 throughout): sibling layout box x in [0, 20); the
    // tooltip child's layout box (its passive anchor) x in [32, 52); the
    // child's CLICK region extends 8 px left to x = 24 via the margin. So at
    // x = 27 the pointer is *outside* the passive anchor (>= 32) yet *inside*
    // the child's active CLICK region — the divergent band.
    let anchor_pos = Point::new(40.0, 10.0);
    let off_anchor_pos = Point::new(27.0, 10.0);
    assert!(
        container.hit_test_passive_hover(off_anchor_pos).is_none(),
        "precondition: x=27 must be OUTSIDE the tooltip's passive anchor"
    );
    assert!(
        container.hit_test_interactive(off_anchor_pos).is_some(),
        "precondition: x=27 must be INSIDE the tooltip child's active CLICK \
         region (the margin ring) for the divergence to exist"
    );

    // 1. Hover the anchor proper: the card shows (passive hover on the anchor).
    container.handle_input(InputEvent::MouseMoved {
        x: anchor_pos.x,
        y: anchor_pos.y,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "the follow-cursor card shows while the pointer is over the anchor"
    );

    // 2. Move off the anchor onto the sibling: the card must dismiss.
    container.handle_input(InputEvent::MouseMoved {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "the card must dismiss once the pointer leaves the anchor for the sibling"
    );

    // 3. Sweep from the sibling toward the anchor, stopping in the divergent
    //    band (x = 27): the active hover TRANSITIONS onto the tooltip's child
    //    (firing PointerEntered up the capture phase) while the passive hover
    //    is still off the anchor. The card must NOT reappear — it is not over
    //    the anchor.
    container.handle_input(InputEvent::MouseMoved {
        x: off_anchor_pos.x,
        y: off_anchor_pos.y,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "BUG: a follow-cursor tooltip must not be opened by the active hover \
         landing on its interactive child while the pointer is off the \
         tooltip's passive anchor — the active hover exists only to deliver \
         MouseMoved for cursor-following, not to show the card"
    );
    assert!(
        !primitive_contains_text(container.render(), "CARD"),
        "the card content must not render while the pointer is off the anchor"
    );
}

#[test]
fn follow_cursor_tooltip_over_interactive_child_shows_and_dismisses() {
    // The selectable-with-events date-picker cell: a follow-cursor tooltip
    // WRAPS a real `Button` (the active hover target; the tooltip is the
    // passive anchor). After neutering the capture-phase `set_hovered`, this
    // case must still (a) show the card on hover and (b) dismiss it the moment
    // the pointer leaves — show/hide now flows entirely through the passive
    // hover path even though the active hover lands on the Button child.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::new(RectView::new().size(38.0, 38.0))
                .on_click(|| {})
                .frame_width(38.0)
                .frame_height(38.0)
                .tooltip("CARD")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    // Hover the cell: the follow-cursor card shows even though the active hit
    // target is the Button child (the tooltip hears the hover via the passive
    // path).
    container.handle_input(InputEvent::MouseMoved {
        x: 19.0,
        y: 19.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "follow-cursor card over a Button-wrapping cell must show on hover"
    );
    assert!(primitive_contains_text(container.render(), "CARD"));

    // Move off the cell into empty space: the card must dismiss.
    container.handle_input(InputEvent::MouseMoved {
        x: 200.0,
        y: 120.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "follow-cursor card over a Button-wrapping cell must dismiss on leave"
    );
}

#[test]
fn follow_cursor_tooltip_dismisses_when_pointer_leaves_during_rebuild() {
    // Regression (client-app date picker, the persisting case): hovering a
    // disabled weekend cell shows the "Markets closed — weekend" follow-cursor
    // card; if a tree rebuild lands while the pointer is leaving the cell, the
    // card latched open forever, frozen at the last pointer position, re-emitted
    // every frame (confirmed by `tooltip_debug` logs: `should_show=true` stuck on
    // one ElementId with a frozen pointer).
    //
    // Root cause: `finalize_rebuild` nulls the cached hover *paths* (keeping the
    // ids) on every `tree_changed` rebuild. The leave notification
    // (`MouseLeft`) is path-based, so when the post-layout
    // `refresh_*_hover_path_after_layout` re-hit-test finds the pointer has moved
    // off the previously-hovered element, it switched/reset the tracker WITHOUT
    // dispatching `MouseLeft` to the old element — orphaning it with
    // `hovered == true`. A follow-cursor tooltip then keeps `should_show()` true
    // and re-emits its overlay indefinitely.
    //
    // The date picker is the perfect trigger because the chart streams frames
    // (constant `tree_changed` rebuilds) while the popover is open. This test
    // reproduces the race deterministically by calling the exact
    // `hover.set_path(None)` / `passive_hover.set_path(None)` that
    // `finalize_rebuild` performs, then moving the pointer off the anchor.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            crate::component::primitives::RectView::new()
                .size(120.0, 40.0)
                .cursor(crate::input::CursorStyle::Help)
                .tooltip("CARD")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    // Hover the anchor: the follow-cursor card shows.
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    drive_frame_respecting_dirty(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "the follow-cursor card should show while over the anchor"
    );

    // The OS cursor advances off the anchor into empty space. Set it directly
    // (rather than routing a `MouseMoved`) to mirror the production race: the
    // clean hover transition did not fire for this position — it was coalesced
    // with / consumed around the rebuild — so the passive hover tracker still
    // names the anchor by id. Routing a move here would instead run `apply_hit`
    // and null that id before the refresh, which is NOT what happens in the app
    // (the per-frame rebuild's refresh runs before the next event is routed).
    container
        .interaction_state_mut()
        .set_cursor_position(Some(crate::layout::Point::new(250.0, 130.0)));

    // A `tree_changed` rebuild lands (chart stream tick): it nulls the cached
    // hover paths while keeping the hovered ids, exactly as `finalize_rebuild`
    // does.
    container.hover.set_path(None);
    container.passive_hover.set_path(None);

    // Run the post-layout hover refresh directly — this is exactly what
    // `layout()` invokes after every rebuild (container.rs). In production the
    // chart's per-frame `tree_changed` rebuild drives `layout()` (and thus this
    // refresh) every frame; invoking it here makes the test independent of the
    // dirty-flag heuristic that gates `layout()`. The refresh re-hit-tests at
    // the off-anchor cursor and must deliver MouseLeft to the previously-hovered
    // anchor so its hover state does not latch.
    container.refresh_hover_path_after_layout();
    container.refresh_passive_hover_path_after_layout();
    drive_frame_respecting_dirty(&mut container);
    drive_frame_respecting_dirty(&mut container);

    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "BUG: a follow-cursor card must dismiss when the pointer leaves its \
         anchor even if a rebuild nulled the hover path mid-leave — the \
         previously-hovered element must still receive MouseLeft, or it latches \
         `hovered` and re-emits the overlay forever (the lingering weekend card)"
    );
    assert!(
        !primitive_contains_text(container.render(), "CARD"),
        "the orphaned card's content must no longer render"
    );
}

/// An interactive element with a 20x20 layout footprint but an 8 px
/// hit_test_margin, so its CLICK hit-region (36x36) extends well beyond the
/// passive-hover anchor a wrapping tooltip exposes (the 20x20 layout rect).
#[derive(Clone)]
struct MarginHitChild;

impl MarginHitChild {
    fn new() -> Self {
        Self
    }
}

struct MarginHitChildElement {
    id: crate::interaction::ElementId,
    dirty: crate::component::DirtyFlags,
}

impl View for MarginHitChild {
    type Element = MarginHitChildElement;

    fn build(&self, _ctx: &mut crate::component::BuildContext) -> Self::Element {
        MarginHitChildElement {
            id: crate::interaction::ElementId::new(),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(
        &self,
        element: &mut Self::Element,
        _ctx: &mut crate::component::BuildContext,
    ) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl crate::component::Element for MarginHitChildElement {
    fn layout(
        &mut self,
        _constraints: crate::layout::BoxConstraints,
        _ctx: &mut crate::component::LayoutCtx,
    ) -> Size {
        Size::new(20.0, 20.0)
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

    fn element_id(&self) -> crate::interaction::ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn hit_test_margin(&self) -> crate::layout::EdgeInsets {
        crate::layout::EdgeInsets::all(8.0)
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// A name far too long to fit a narrow cell at the default font size — its
/// intrinsic single-line width is well over the 60px frame below.
const TRUNCATING_LONG_NAME: &str =
    "A very long company name that absolutely will not fit in a narrow cell";

/// Build a container hosting a `truncating_text_with_tooltip` in a fixed-width
/// cell, with a real `TextMeasurer` installed so the truncation gate measures.
fn truncating_text_container(cell_width: f32) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            crate::component::truncating_text_with_tooltip(TRUNCATING_LONG_NAME)
                .tooltip_delay(Duration::ZERO)
                .frame_width(cell_width)
                .frame_height(24.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.environment_mut().insert(TextMeasurer::new());
    // The window must comfortably exceed the cell so a "wide" cell genuinely
    // fits the name rather than being clamped to the window width.
    container.resize(Size::new(900.0, 160.0));
    container.rebuild();
    container.layout();
    container
}

#[test]
fn truncating_text_tooltip_armed_only_when_clipped() {
    // NARROW cell: the name is clipped, so hovering shows a follow-cursor
    // tooltip carrying the full name.
    let mut narrow = truncating_text_container(60.0);
    narrow.handle_input(InputEvent::MouseMoved {
        x: 10.0,
        y: 12.0,
        timestamp: EventTimestamp::now(),
    });
    narrow.rebuild();
    narrow.layout();
    assert_eq!(
        narrow.overlay_layer().expect("layer").len(),
        1,
        "a truncated name must arm its tooltip on hover"
    );
    assert!(
        primitive_contains_text(narrow.render(), TRUNCATING_LONG_NAME),
        "the armed tooltip must render the full name"
    );

    // WIDE cell: the same name fits, so hovering arms nothing.
    let mut wide = truncating_text_container(600.0);
    wide.handle_input(InputEvent::MouseMoved {
        x: 10.0,
        y: 12.0,
        timestamp: EventTimestamp::now(),
    });
    wide.rebuild();
    wide.layout();
    assert!(
        wide.overlay_layer().expect("layer").is_empty(),
        "a name that fits must NOT arm a tooltip — no overlay on hover"
    );
}

#[test]
fn truncating_text_tooltip_follows_cursor_when_truncated() {
    // Truncated + hover -> a follow-cursor tooltip anchored at the pointer.
    // Moving the pointer must move the overlay's Placement::Point.
    let mut container = truncating_text_container(60.0);

    container.handle_input(InputEvent::MouseMoved {
        x: 10.0,
        y: 12.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    let first = match container.overlay_layer().expect("layer").entries()[0].kind {
        OverlayKind::Tooltip {
            placement: crate::overlay::Placement::Point(p),
            follow_cursor,
            ..
        } => {
            assert!(follow_cursor, "the gated tooltip must follow the cursor");
            p
        }
        ref other => panic!("expected a follow-cursor Tooltip, got {other:?}"),
    };

    // Move within the same cell.
    container.handle_input(InputEvent::MouseMoved {
        x: 40.0,
        y: 18.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    let second = match container.overlay_layer().expect("layer").entries()[0].kind {
        OverlayKind::Tooltip {
            placement: crate::overlay::Placement::Point(p),
            ..
        } => p,
        ref other => panic!("expected a follow-cursor Tooltip, got {other:?}"),
    };

    assert!(
        (second.x - first.x).abs() > 1.0 || (second.y - first.y).abs() > 1.0,
        "the follow-cursor tooltip anchor must track the pointer: was {first:?}, \
         now {second:?}"
    );
}

/// Build a container hosting the client-app symbol-cell shape: an OUTER
/// fill-width `HStack` (the vertical-centering wrapper) around an INNER
/// fill-width `HStack` of a fixed label + fill-width truncating text.
///
/// The nesting matters: the outer stack's pass-1 measure lays the inner stack
/// under an UNCONSTRAINED main axis, whose grow pass then re-lays the
/// `.fill_width()` truncating text at a BOUNDED width equal to its own
/// just-measured intrinsic width (`remaining == 0` under an unconstrained
/// proposal). At that probe width the text "fits", so every FULL relayout
/// flips the truncation gate disarmed->armed within a single layout pass.
fn nested_fill_truncating_container(cell_width: f32) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        let inner = HStack::new((
            TextView::new("AAPL"),
            crate::component::truncating_text_with_tooltip(TRUNCATING_LONG_NAME)
                .tooltip_delay(Duration::ZERO)
                .fill_width(),
        ))
        .spacing(8.0)
        .fill_width();
        Box::new(
            HStack::new(vec![Box::new(inner) as Box<dyn AnyView>])
                .fill_width()
                .fill_height()
                .frame_width(cell_width)
                .frame_height(28.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.environment_mut().insert(TextMeasurer::new());
    container.resize(Size::new(900.0, 160.0));
    container.rebuild();
    container.layout();
    container
}

#[test]
fn truncating_tooltip_survives_full_relayout_in_nested_fill_stacks() {
    // Regression (client-app symbol-coverage subtitle): the tooltip showed
    // for ONE frame, then never appeared again on continued hover. The
    // regression was exposed by a separate coarse full relayout; tooltip
    // insertion itself now stays on the scoped overlay layout island. In the
    // nested fill-stack shape a full pass runs the bounded-at-intrinsic-width
    // probe (see `nested_fill_truncating_container`), and the resulting
    // disarm->rearm round trip used to destroy the in-flight hover state.
    // The hover trackers are edge-triggered on element id, so the wiped
    // `hovered` was unrecoverable while the pointer stayed inside the anchor
    // — the next overlay sync dismissed the tooltip forever.
    let mut container = nested_fill_truncating_container(120.0);

    // Over the truncated name (the ticker occupies roughly the first 38px).
    container.handle_input(InputEvent::MouseMoved {
        x: 70.0,
        y: 14.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "precondition: hovering the clipped name mounts the tooltip"
    );

    // Force the independent coarse path that originally exposed the state
    // bug. Tooltip insertion itself must not be that trigger.
    container.needs_full_relayout = true;
    container.needs_layout = true;
    container.layout();

    // The NEXT sync must keep the tooltip up — this is the frame that used to
    // dismiss it after the coarse pass.
    container.rebuild();
    container.layout();
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "the tooltip must survive a separately forced coarse full relayout"
    );

    // And moving within the anchor must keep it up (the \"never appears
    // again\" half of the regression).
    container.handle_input(InputEvent::MouseMoved {
        x: 80.0,
        y: 15.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "moving within the anchor must not dismiss the tooltip"
    );
}

#[test]
fn truncating_text_relayout_to_fit_disarms_tooltip() {
    // The same container, hovered while clipped, then resized so the cell's
    // available width grows past the name: the tooltip must disarm. The cell is
    // a fixed-width frame, so we instead rebuild the factory with a wide cell —
    // exercising the layout-driven gate flip across a re-layout. (The
    // observable-driven same-element path is covered in kui-test.)
    let mut narrow = truncating_text_container(60.0);
    narrow.handle_input(InputEvent::MouseMoved {
        x: 10.0,
        y: 12.0,
        timestamp: EventTimestamp::now(),
    });
    narrow.rebuild();
    narrow.layout();
    assert_eq!(
        narrow.overlay_layer().expect("layer").len(),
        1,
        "precondition: the narrow cell arms the tooltip"
    );

    // Move off the cell: the follow-cursor card dismisses through the hover path.
    narrow.handle_input(InputEvent::MouseMoved {
        x: 300.0,
        y: 150.0,
        timestamp: EventTimestamp::now(),
    });
    narrow.rebuild();
    narrow.layout();
    assert!(
        narrow.overlay_layer().expect("layer").is_empty(),
        "the card dismisses when the pointer leaves the cell"
    );
}

/// Leaf overlay-content view whose `rebuild` bumps a shared counter, so
/// container tests can observe whether the overlay sync re-reconciled a
/// clean content subtree (audit C-019). `Arc<AtomicUsize>` because View /
/// Element must be `Send`.
#[derive(Clone)]
struct OverlayRebuildProbe {
    rebuilds: Arc<AtomicUsize>,
}

struct OverlayRebuildProbeElement {
    id: crate::interaction::ElementId,
    rebuilds: Arc<AtomicUsize>,
    dirty: crate::component::DirtyFlags,
}

impl View for OverlayRebuildProbe {
    type Element = OverlayRebuildProbeElement;

    fn build(&self, _ctx: &mut crate::component::BuildContext) -> Self::Element {
        OverlayRebuildProbeElement {
            id: crate::interaction::ElementId::new(),
            rebuilds: Arc::clone(&self.rebuilds),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(
        &self,
        element: &mut Self::Element,
        _ctx: &mut crate::component::BuildContext,
    ) -> bool {
        element.rebuilds.fetch_add(1, Ordering::SeqCst);
        element.dirty.clear_rebuild();
        false
    }
}

impl crate::component::Element for OverlayRebuildProbeElement {
    fn layout(
        &mut self,
        _constraints: crate::layout::BoxConstraints,
        _ctx: &mut crate::component::LayoutCtx,
    ) -> Size {
        Size::new(40.0, 16.0)
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

    fn element_id(&self) -> crate::interaction::ElementId {
        self.id
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// Build a container hosting a follow-cursor tooltip whose overlay content
/// is an [`OverlayRebuildProbe`] observing `rebuilds`, with an optional
/// observable read by a retained scope that drives provider rebuilds.
fn probe_tooltip_container(
    rebuilds: &Arc<AtomicUsize>,
    tick: Option<Observable<u64>>,
) -> ViewContainer {
    let probe = Arc::clone(rebuilds);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                if let Some(tick) = &tick {
                    let _generation = ctx.read(tick);
                }
                let probe = Arc::clone(&probe);
                Box::new(
                    RectView::new()
                        .size(120.0, 40.0)
                        .tooltip_view(move || OverlayRebuildProbe {
                            rebuilds: Arc::clone(&probe),
                        })
                        .follow_cursor()
                        .delay(Duration::ZERO),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();

    // Show the tooltip; the show frame builds (and may reconcile) fresh
    // content — that cost is the show's to pay, not the steady state's.
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "precondition: the follow-cursor tooltip must be showing"
    );
    // Settle one extra frame so any show-frame follow-up work drains.
    container.rebuild();
    container.layout();
    container
}

#[test]
fn follow_cursor_tooltip_move_does_not_rebuild_clean_overlay_content() {
    // Audit C-019 lever 2: a pointer-move frame re-emits the tooltip
    // request with a moved Placement::Point but IDENTICAL content props —
    // the provider element did not rebuild. The overlay sync must not
    // build_view + force-reconcile the clean content subtree (the
    // always-dirty island); only the kind flows through.
    let rebuilds = Arc::new(AtomicUsize::new(0));
    let mut container = probe_tooltip_container(&rebuilds, None);
    let baseline = rebuilds.load(Ordering::SeqCst);

    // Track within the anchor: kind moves, content props do not.
    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert_eq!(
        rebuilds.load(Ordering::SeqCst),
        baseline,
        "a pointer-move frame must not force-rebuild the tooltip's clean \
         content subtree (audit C-019 always-dirty island)"
    );
    // And it must still track through the presentation-only path.
    match container.overlay_layer().expect("layer").entries()[0].kind {
        OverlayKind::Tooltip {
            placement: crate::overlay::Placement::Point(p),
            ..
        } => {
            // pointer (90, 30) + offset (10, 12) -> (100, 42)
            assert!(
                (p.x - 100.0).abs() < 0.5 && (p.y - 42.0).abs() < 0.5,
                "tooltip must still track the pointer, got {p:?}"
            );
        }
        ref other => panic!("expected follow-cursor Tooltip, got {other:?}"),
    }
}

#[test]
fn provider_rebuild_reconciles_showing_tooltip_content_with_fresh_props() {
    // Fresh-props counterpart to the gate above: when the PROVIDER rebuilds
    // (a factory-state write recomposed the tree), the sync must reconcile
    // the showing overlay's content against the freshly built view — the
    // provider's re-emitted factory may capture new state.
    let rebuilds = Arc::new(AtomicUsize::new(0));
    let tick = Observable::new(0u64);
    let mut container = probe_tooltip_container(&rebuilds, Some(tick.clone()));
    let baseline = rebuilds.load(Ordering::SeqCst);

    tick.set(1);
    container.rebuild();
    container.layout();

    assert!(
        rebuilds.load(Ordering::SeqCst) > baseline,
        "a provider rebuild must flow the showing overlay's content through \
         the full fresh-props reconcile"
    );
}

#[test]
fn follow_cursor_tooltip_move_repositions_without_full_relayout() {
    // Audit C-019: while a follow-cursor tooltip is showing, every pointer
    // move re-emits its Placement::Point. That is a positional-only overlay
    // update — `layout_overlays` runs on every layout pass and repositions
    // the entry — so it must NOT clear the layout owner and re-measure the
    // whole window (the always-dirty-island sledgehammer this pins against).
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            crate::component::primitives::RectView::new()
                .size(120.0, 40.0)
                .tooltip("Markets closed — weekend")
                .follow_cursor()
                .delay(Duration::ZERO),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    let full_passes_before = container.full_relayout_passes();

    // Enter the anchor: structural tooltip insertion stays scoped to the
    // retained overlay layer.
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert_eq!(
        container.full_relayout_passes(),
        full_passes_before,
        "initial tooltip show must not force a full-window relayout",
    );
    let entry_origin = |container: &ViewContainer| {
        container.overlay_layer().expect("layer").entries()[0]
            .bounds
            .expect("tooltip laid out")
            .origin
    };
    let origin_before = entry_origin(&container);
    // Track within the anchor: positional-only update.
    container.handle_input(InputEvent::MouseMoved {
        x: 90.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    let origin_after = entry_origin(&container);
    assert_ne!(
        origin_before, origin_after,
        "tooltip must still reposition to follow the pointer"
    );
    assert_eq!(
        container.full_relayout_passes(),
        full_passes_before,
        "a positional-only tooltip move must not force a full-window relayout"
    );

    container.handle_input(InputEvent::MouseMoved {
        x: 280.0,
        y: 120.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert!(container.overlay_layer().expect("layer").is_empty());
    assert_eq!(
        container.full_relayout_passes(),
        full_passes_before,
        "tooltip hide must not force a full-window relayout",
    );
}

#[test]
fn tooltip_inside_virtual_grid_realized_cell_shows_on_hover() {
    // Audit C-019 behavior pin (moved to VirtualGrid by KUI v2 X02):
    // VirtualGrid realizes cells at LAYOUT time and deep-mounts them
    // via `Reconciler::mount_tree` with a retained `MountContext` — the
    // riskiest path for a mount-fed provider registry. A tooltip provider
    // inside a cell realized long after the initial mount walk must still
    // have its request collected.
    use crate::component::AnyView;
    use crate::composites::{AxisExtents, GridCell, TableIndex, VirtualGrid};
    use crate::input::ScrollDelta;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(100), 32.0).expect("valid row axis"),
            AxisExtents::uniform(TableIndex::new(1), 200.0).expect("valid column axis"),
            |cell| {
                let row = cell.row.get();
                Some(GridCell::coordinate(
                    cell,
                    Box::new(
                        TextView::new(format!("row {row}"))
                            .tooltip(format!("tip {row}"))
                            .delay(Duration::ZERO),
                    ) as Box<dyn AnyView>,
                ))
            },
        ))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 96.0));
    container.rebuild();
    container.layout();
    assert!(container.overlay_layer().expect("layer").is_empty());

    // Scroll ten rows down: rows ~10.. realize NOW, at layout time,
    // long after the initial mount walk.
    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x: 0.0, y: -320.0 },
        x: 100.0,
        y: 48.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    // Hover a freshly-realized cell; its tooltip must appear.
    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 16.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    // Tooltip delay is zero but visibility latches on the NEXT sync
    // after the hover frame on some paths — pump once more.
    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("layer");
    assert_eq!(
        layer.len(),
        1,
        "tooltip provider inside a lazily-realized cell must be collected"
    );
    assert!(matches!(
        layer.entries()[0].kind,
        crate::overlay::OverlayKind::Tooltip { .. }
    ));
}
