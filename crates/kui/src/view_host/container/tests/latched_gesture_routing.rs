//! Latched gesture / pointer paths must dispatch by element identity
//! (audit G2).
//!
//! Two stateful latches capture a raw child-index path at gesture start and
//! reuse it for every subsequent event of the interaction:
//!
//! 1. `gesture_target` — feeds [`ViewContainer::route_gesture`]'s
//!    `element_at_path_mut` dispatch (press / drag / long-press).
//! 2. `pointer_gesture_latch` — feeds
//!    `route_pointer_gesture_along_path`'s leaf-to-root walk
//!    (trackpad pan/zoom).
//!
//! Index paths are positional. A live-data rebuild that inserts or
//! removes siblings mid-interaction shifts the indices, so a latch
//! reused verbatim resolves to whatever element NOW occupies the old
//! slots — wrong-element delivery, not a safe miss (`Pressable`'s
//! `on_gesture` gates only on bounds). The capture channel documents
//! the correct discipline (`capture.rs`: the id is the only source of
//! truth; every event resolves a fresh path via `path_for_id`); these
//! tests pin the same discipline onto both latches: re-resolve by
//! id per event, fall back to the cached path only when its leaf still
//! IS the latched element, and CANCEL the interaction when the element
//! is unreachable — never deliver to an impostor.

use super::*;
use crate::component::{ElementNode, EventContext, PointerGestureEvent, RebuildOutcome};
use crate::event::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind,
};
use crate::gesture::Gesture;
use crate::input::ScrollDelta;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

/// What a [`ChannelRecorderElement`] observed, tagged by channel+kind.
type ChannelLog = Arc<Mutex<Vec<(ElementId, &'static str)>>>;

/// Leaf that records every delivery on the two latched channels plus
/// stateless pointer signals and
/// reports `handled` (so walks stop at it, mirroring real interactive
/// widgets). Participates in both hit-testing (gesture latch) and
/// pointer-signal routing (stateless scroll plus latched pan/zoom).
struct ChannelRecorderElement {
    id: ElementId,
    log: ChannelLog,
    dirty: crate::component::DirtyFlags,
}

impl ChannelRecorderElement {
    fn node(id: ElementId, log: &ChannelLog) -> ElementNode {
        ElementNode::new(Self {
            id,
            log: Arc::clone(log),
            dirty: crate::component::DirtyFlags::default(),
        })
    }
}

impl Element for ChannelRecorderElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(50.0, 60.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn crate::component::EventHandler> {
        Some(self)
    }
}

impl crate::component::EventHandler for ChannelRecorderElement {
    fn on_gesture(
        &mut self,
        gesture: &Gesture,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        let kind = match gesture {
            Gesture::Press { phase, .. } => match phase {
                crate::gesture::PressPhase::Started => "press_started",
                crate::gesture::PressPhase::Ended => "press_ended",
                crate::gesture::PressPhase::Cancelled => "press_cancelled",
            },
            Gesture::Drag { phase, .. } => match phase {
                crate::gesture::DragPhase::Started => "drag_started",
                crate::gesture::DragPhase::Updated => "drag_updated",
                crate::gesture::DragPhase::Ended => "drag_ended",
                crate::gesture::DragPhase::Cancelled => "drag_cancelled",
            },
            Gesture::LongPress { .. } => "long_press",
            Gesture::Tap { .. } => "tap",
        };
        self.log.lock().expect("log lock").push((self.id, kind));
        EventOutcome::handled()
    }

    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        let PointerSignalEvent::Scroll { .. } = event else {
            return EventOutcome::ignored();
        };
        self.log.lock().expect("log lock").push((self.id, "signal"));
        EventOutcome::handled()
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        let kind = match event.phase() {
            crate::component::PointerGesturePhase::Start => "pan_start",
            crate::component::PointerGesturePhase::Update => "pan_update",
            crate::component::PointerGesturePhase::End => "pan_end",
            crate::component::PointerGesturePhase::Cancel => "pan_cancel",
        };
        self.log.lock().expect("log lock").push((self.id, kind));
        EventOutcome::handled()
    }
}

/// Middle container slotting children at fixed 50 px intervals BY
/// INDEX (same shape as the G1 step-1 fixture): removing the first
/// child shifts every remaining sibling one slot left.
struct LatchMiddleElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: crate::component::DirtyFlags,
}

impl Element for LatchMiddleElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.child_bounds.clear();
        for (i, child) in self.children.iter_mut().enumerate() {
            let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);
            self.child_bounds.push(Rect::from_xywh(
                i as f32 * 50.0,
                0.0,
                size.width,
                size.height,
            ));
        }
        constraints.constrain(Size::new(self.children.len() as f32 * 50.0, 60.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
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
}

/// Root element: a single full-size middle child (deep list at depth 2).
struct LatchRootElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: crate::component::DirtyFlags,
}

impl Element for LatchRootElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = constraints.constrain(Size::new(400.0, 400.0));
        if let Some(middle) = self.children.first_mut() {
            let _ = middle
                .as_element_mut()
                .layout(BoxConstraints::unbounded(), ctx);
        }
        self.child_bounds.clear();
        self.child_bounds.push(Rect::new(Point::ZERO, size));
        size
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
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
}

/// Root view that drops the FIRST deep leaf during rebuild when
/// `drop_first` is set. `report_no_change` selects the outcome lie:
/// `false` reports `ContentChanged` (structural_version pinned but the
/// eager `refresh_id_to_path` runs — the common lossy-container shape);
/// `true` reports `NoChange` (no refresh at all — the pathological
/// container whose id index goes stale, used to exercise the
/// unreachable-latch cancel path).
#[derive(Clone)]
struct LatchListView {
    root_id: ElementId,
    middle_id: ElementId,
    leaf_ids: [ElementId; 3],
    drop_first: Arc<AtomicBool>,
    report_no_change: Arc<AtomicBool>,
    log: ChannelLog,
}

impl View for LatchListView {
    type Element = LatchRootElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let leaves: Vec<ElementNode> = self
            .leaf_ids
            .iter()
            .map(|&id| ChannelRecorderElement::node(id, &self.log))
            .collect();
        let middle = LatchMiddleElement {
            id: self.middle_id,
            children: leaves,
            child_bounds: Vec::new(),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        };
        LatchRootElement {
            id: self.root_id,
            children: vec![ElementNode::new(middle)],
            child_bounds: Vec::new(),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        _ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        if self.drop_first.load(Ordering::Relaxed) {
            let middle = element.children[0]
                .as_element_mut()
                .as_any_mut()
                .downcast_mut::<LatchMiddleElement>()
                .expect("middle child is a LatchMiddleElement");
            if middle.children.len() == self.leaf_ids.len() {
                middle.children.remove(0);
            }
        }
        if self.report_no_change.load(Ordering::Relaxed) {
            RebuildOutcome::NoChange
        } else {
            RebuildOutcome::ContentChanged
        }
    }
}

struct LatchRig {
    container: ViewContainer,
    log: ChannelLog,
    drop_first: Arc<AtomicBool>,
    report_no_change: Arc<AtomicBool>,
    leaf_ids: [ElementId; 3],
}

fn latch_rig_with(wrap: impl Fn(LatchListView) -> Box<dyn AnyView> + Send + 'static) -> LatchRig {
    let log: ChannelLog = Arc::new(Mutex::new(Vec::new()));
    let view = LatchListView {
        root_id: ElementId::new(),
        middle_id: ElementId::new(),
        leaf_ids: [ElementId::new(), ElementId::new(), ElementId::new()],
        drop_first: Arc::new(AtomicBool::new(false)),
        report_no_change: Arc::new(AtomicBool::new(false)),
        log: Arc::clone(&log),
    };
    let leaf_ids = view.leaf_ids;
    let drop_first = Arc::clone(&view.drop_first);
    let report_no_change = Arc::clone(&view.report_no_change);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || wrap(view.clone()));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    LatchRig {
        container,
        log,
        drop_first,
        report_no_change,
        leaf_ids,
    }
}

fn latch_rig() -> LatchRig {
    latch_rig_with(|view| Box::new(view))
}

fn latch_rig_with_tooltip() -> LatchRig {
    latch_rig_with(|view| {
        Box::new(
            view.tooltip_view(|| RectView::new().size(180.0, 80.0))
                .delay(Duration::ZERO)
                .follow_cursor(),
        )
    })
}

fn latch_rig_with_popup() -> (LatchRig, Observable<bool>) {
    let visible = Observable::new(false);
    let factory_visible = visible.clone();
    let rig = latch_rig_with(move |view| {
        let scope_visible = factory_visible.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            view.clone().with_popup(ctx.read(&scope_visible), || {
                RectView::new().size(180.0, 80.0)
            })
        }))
    });
    (rig, visible)
}

impl LatchRig {
    /// Drop the first deep leaf on a rebuild WITHOUT a layout pass —
    /// the rebuild→layout window every real frame has. Indices shift
    /// (b: [0,1]→[0,0]; c: [0,2]→[0,1]) while every latched path still
    /// points at the old slots.
    fn drop_first_sibling_mid_interaction(&mut self) {
        self.drop_first.store(true, Ordering::Relaxed);
        mark_fixture_root_dirty(&mut self.container);
        self.container.rebuild();
    }

    fn mouse_button(&mut self, pressed: bool, x: f32, y: f32) {
        self.container.handle_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            x,
            y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        });
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        self.container.handle_input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
    }

    fn scroll(&mut self, x: f32, y: f32) {
        let event = PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: 5.0 },
            x,
            y,
            timestamp: EventTimestamp::now(),
        };
        self.container.route_pointer_signal_event(&event);
    }

    fn pan_zoom(&mut self, event: &PointerGestureEvent) {
        self.container.route_pointer_gesture_event(event);
    }

    fn wheel(&mut self, event: WheelSequenceEvent) -> EventOutcome {
        self.container.handle_wheel_sequence_input(event)
    }

    fn take_log(&self) -> Vec<(ElementId, &'static str)> {
        std::mem::take(&mut *self.log.lock().expect("log lock"))
    }

    fn entries_for(&self, log: &[(ElementId, &'static str)], id: ElementId) -> Vec<&'static str> {
        log.iter()
            .filter(|(entry_id, _)| *entry_id == id)
            .map(|(_, kind)| *kind)
            .collect()
    }
}

fn timestamp_after(base: EventTimestamp, millis: u64) -> EventTimestamp {
    EventTimestamp::new(
        base.instant + Duration::from_millis(millis),
        base.instant + Duration::from_millis(millis),
        base.tick + millis,
    )
}

fn wheel_direct(id: u64, event: PointerGestureEvent) -> WheelSequenceEvent {
    WheelSequenceEvent {
        id: WheelSequenceId(id),
        kind: WheelSequenceKind::Direct(event),
    }
}

fn wheel_momentum(
    id: u64,
    phase: PointerMomentumPhase,
    x: f32,
    y: f32,
    timestamp: EventTimestamp,
) -> WheelSequenceEvent {
    WheelSequenceEvent {
        id: WheelSequenceId(id),
        kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
            signal: PointerSignalEvent::Scroll {
                delta: ScrollDelta::Pixels { x: 0.0, y: 5.0 },
                x,
                y,
                timestamp,
            },
            phase,
        }),
    }
}

fn start_and_end_wheel(rig: &mut LatchRig, id: u64, x: f32, y: f32, base: EventTimestamp) {
    let _ = rig.wheel(wheel_direct(
        id,
        PointerGestureEvent::PanZoomStart {
            x,
            y,
            timestamp: base,
        },
    ));
    let _ = rig.wheel(wheel_direct(
        id,
        PointerGestureEvent::PanZoomEnd {
            x,
            y,
            timestamp: timestamp_after(base, 8),
        },
    ));
}

#[test]
fn window_blur_delivers_press_cancel_before_clearing_latch() {
    let mut rig = latch_rig();
    let id = rig.leaf_ids[1];
    rig.mouse_button(true, 75.0, 30.0);
    rig.take_log();

    rig.container.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, id), vec!["press_cancelled"]);
    assert!(!rig.container.gesture_arena.has_active_press());
    assert!(rig.container.gesture_target.is_none());
}

#[test]
fn window_leave_delivers_press_cancel_before_clearing_latch() {
    let mut rig = latch_rig();
    let id = rig.leaf_ids[1];
    rig.mouse_button(true, 75.0, 30.0);
    rig.take_log();

    rig.container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, id), vec!["press_cancelled"]);
    assert!(!rig.container.gesture_arena.has_active_press());
    assert!(rig.container.gesture_target.is_none());
}

#[test]
fn window_blur_delivers_pan_zoom_cancel_before_clearing_latch() {
    let mut rig = latch_rig();
    let id = rig.leaf_ids[1];
    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    rig.take_log();

    rig.container.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, id), vec!["pan_cancel"]);
    assert!(rig.container.pointer_gesture_latch.is_none());
}

#[test]
fn window_leave_delivers_pan_zoom_cancel_before_clearing_latch() {
    let mut rig = latch_rig();
    let id = rig.leaf_ids[1];
    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    rig.take_log();

    rig.container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, id), vec!["pan_cancel"]);
    assert!(rig.container.pointer_gesture_latch.is_none());
}

#[test]
fn wheel_momentum_tail_stays_on_direct_target_after_pointer_moves() {
    let mut rig = latch_rig();
    let [_, direct, under_pointer] = rig.leaf_ids;
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 1, 75.0, 30.0, base);
    rig.take_log();

    rig.mouse_move(125.0, 30.0);
    rig.take_log();
    let _ = rig.wheel(wheel_momentum(
        1,
        PointerMomentumPhase::Start,
        125.0,
        30.0,
        timestamp_after(base, 9),
    ));

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, direct), vec!["signal"]);
    assert!(rig.entries_for(&log, under_pointer).is_empty());
}

#[test]
fn wheel_momentum_tail_ignores_tooltip_mounted_under_the_cursor() {
    let mut rig = latch_rig_with_tooltip();
    let direct = rig.leaf_ids[1];
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 2, 75.0, 30.0, base);
    rig.take_log();

    rig.mouse_move(125.0, 30.0);
    rig.container.rebuild();
    rig.container.layout();
    rig.take_log();
    let tooltip_bounds = rig
        .container
        .overlay_layer()
        .expect("overlay layer")
        .entries()
        .iter()
        .find(|entry| matches!(entry.kind, OverlayKind::Tooltip { .. }))
        .and_then(|entry| entry.bounds)
        .expect("zero-delay tooltip must be mounted and laid out");
    let tail_position = tooltip_bounds.center();
    let fresh_target = rig
        .container
        .hit_test_pointer_signal_target(tail_position)
        .expect("mounted tooltip must be the fresh signal winner")
        .0;
    assert_ne!(fresh_target, direct);
    let _ = rig.wheel(wheel_momentum(
        2,
        PointerMomentumPhase::Start,
        tail_position.x,
        tail_position.y,
        timestamp_after(base, 9),
    ));

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, direct), vec!["signal"]);
}

#[test]
fn wheel_momentum_tail_ignores_new_opaque_overlay() {
    let (mut rig, popup_visible) = latch_rig_with_popup();
    let direct = rig.leaf_ids[1];
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 3, 75.0, 30.0, base);
    rig.take_log();

    popup_visible.set(true);
    rig.container.rebuild();
    rig.container.layout();
    let popup_bounds = rig
        .container
        .overlay_layer()
        .expect("overlay layer")
        .entries()
        .iter()
        .find(|entry| matches!(entry.kind, OverlayKind::Popup { .. }))
        .and_then(|entry| entry.bounds)
        .expect("popup must be mounted and laid out");
    let tail_position = popup_bounds.center();
    let fresh_target = rig
        .container
        .hit_test_pointer_signal_target(tail_position)
        .expect("opaque popup boundary must be the fresh signal winner")
        .0;
    assert_ne!(fresh_target, direct);
    let _ = rig.wheel(wheel_momentum(
        3,
        PointerMomentumPhase::Start,
        tail_position.x,
        tail_position.y,
        timestamp_after(base, 9),
    ));

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, direct), vec!["signal"]);
}

#[test]
fn wheel_momentum_removed_target_safe_misses_without_retargeting() {
    let mut rig = latch_rig();
    let [removed, replacement, _] = rig.leaf_ids;
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 4, 25.0, 30.0, base);
    rig.take_log();
    rig.drop_first_sibling_mid_interaction();

    let outcome = rig.wheel(wheel_momentum(
        4,
        PointerMomentumPhase::Start,
        25.0,
        30.0,
        timestamp_after(base, 9),
    ));

    assert!(outcome.is_ignored());
    let log = rig.take_log();
    assert!(rig.entries_for(&log, removed).is_empty());
    assert!(rig.entries_for(&log, replacement).is_empty());
}

#[test]
fn wheel_momentum_missing_candidate_start_safe_misses() {
    let mut rig = latch_rig();
    let outcome = rig.wheel(wheel_momentum(
        5,
        PointerMomentumPhase::Start,
        75.0,
        30.0,
        EventTimestamp::now(),
    ));

    assert!(outcome.is_ignored());
    assert!(rig.take_log().is_empty());
}

#[test]
fn wheel_momentum_duplicate_start_dispatches_once_as_update() {
    let mut rig = latch_rig();
    let direct = rig.leaf_ids[1];
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 6, 75.0, 30.0, base);
    rig.take_log();

    for millis in [9, 10] {
        let _ = rig.wheel(wheel_momentum(
            6,
            PointerMomentumPhase::Start,
            125.0,
            30.0,
            timestamp_after(base, millis),
        ));
    }

    assert_eq!(
        rig.entries_for(&rig.take_log(), direct),
        vec!["signal", "signal"]
    );
}

#[test]
fn wheel_momentum_mismatched_start_preserves_active_sequence() {
    let mut rig = latch_rig();
    let direct = rig.leaf_ids[1];
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 7, 75.0, 30.0, base);
    rig.take_log();
    let _ = rig.wheel(wheel_momentum(
        7,
        PointerMomentumPhase::Start,
        125.0,
        30.0,
        timestamp_after(base, 9),
    ));
    rig.take_log();

    let invalid = rig.wheel(wheel_momentum(
        8,
        PointerMomentumPhase::Start,
        125.0,
        30.0,
        timestamp_after(base, 10),
    ));
    assert!(invalid.is_ignored());
    let _ = rig.wheel(wheel_momentum(
        7,
        PointerMomentumPhase::Update,
        125.0,
        30.0,
        timestamp_after(base, 11),
    ));

    assert_eq!(rig.entries_for(&rig.take_log(), direct), vec!["signal"]);
}

#[test]
fn wheel_momentum_update_recovers_dropped_start_once() {
    let mut rig = latch_rig();
    let direct = rig.leaf_ids[1];
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 9, 75.0, 30.0, base);
    rig.take_log();

    let _ = rig.wheel(wheel_momentum(
        9,
        PointerMomentumPhase::Update,
        125.0,
        30.0,
        timestamp_after(base, 9),
    ));

    assert_eq!(rig.entries_for(&rig.take_log(), direct), vec!["signal"]);
}

#[test]
fn wheel_momentum_terminal_recovers_dropped_start_once_and_clears() {
    let mut rig = latch_rig();
    let direct = rig.leaf_ids[1];
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 10, 75.0, 30.0, base);
    rig.take_log();

    let _ = rig.wheel(wheel_momentum(
        10,
        PointerMomentumPhase::End,
        125.0,
        30.0,
        timestamp_after(base, 9),
    ));
    let _ = rig.wheel(wheel_momentum(
        10,
        PointerMomentumPhase::Update,
        125.0,
        30.0,
        timestamp_after(base, 10),
    ));

    assert_eq!(rig.entries_for(&rig.take_log(), direct), vec!["signal"]);
}

#[test]
fn late_wheel_end_cannot_close_new_independent_gesture() {
    let mut rig = latch_rig();
    let independent = rig.leaf_ids[2];
    let base = EventTimestamp::now();
    let _ = rig.wheel(wheel_direct(
        11,
        PointerGestureEvent::PanZoomStart {
            x: 75.0,
            y: 30.0,
            timestamp: base,
        },
    ));
    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 125.0,
        y: 30.0,
        timestamp: timestamp_after(base, 1),
    });
    rig.take_log();

    let late = rig.wheel(wheel_direct(
        11,
        PointerGestureEvent::PanZoomEnd {
            x: 75.0,
            y: 30.0,
            timestamp: timestamp_after(base, 2),
        },
    ));
    assert!(late.is_ignored());
    rig.pan_zoom(&PointerGestureEvent::PanZoomUpdate {
        pan_delta: (1.0, 0.0),
        scale_delta: 0.0,
        x: 125.0,
        y: 30.0,
        timestamp: timestamp_after(base, 3),
    });

    assert_eq!(
        rig.entries_for(&rig.take_log(), independent),
        vec!["pan_update"]
    );
}

#[test]
fn late_independent_end_cannot_close_new_wheel_gesture() {
    let mut rig = latch_rig();
    let wheel_target = rig.leaf_ids[2];
    let base = EventTimestamp::now();
    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: base,
    });
    let _ = rig.wheel(wheel_direct(
        12,
        PointerGestureEvent::PanZoomStart {
            x: 125.0,
            y: 30.0,
            timestamp: timestamp_after(base, 1),
        },
    ));
    rig.take_log();

    rig.pan_zoom(&PointerGestureEvent::PanZoomEnd {
        x: 75.0,
        y: 30.0,
        timestamp: timestamp_after(base, 2),
    });
    let _ = rig.wheel(wheel_direct(
        12,
        PointerGestureEvent::PanZoomUpdate {
            pan_delta: (1.0, 0.0),
            scale_delta: 0.0,
            x: 125.0,
            y: 30.0,
            timestamp: timestamp_after(base, 3),
        },
    ));

    assert_eq!(
        rig.entries_for(&rig.take_log(), wheel_target),
        vec!["pan_update"]
    );
}

#[test]
fn regular_signal_clears_wheel_continuation_but_preserves_independent_gesture() {
    let mut rig = latch_rig();
    let [_, independent, signal_target] = rig.leaf_ids;
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 13, 75.0, 30.0, base);
    rig.take_log();
    rig.scroll(125.0, 30.0);
    rig.take_log();
    let tail = rig.wheel(wheel_momentum(
        13,
        PointerMomentumPhase::Start,
        75.0,
        30.0,
        timestamp_after(base, 9),
    ));
    assert!(tail.is_ignored());

    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: timestamp_after(base, 10),
    });
    rig.take_log();
    rig.scroll(125.0, 30.0);
    rig.pan_zoom(&PointerGestureEvent::PanZoomUpdate {
        pan_delta: (1.0, 0.0),
        scale_delta: 0.0,
        x: 125.0,
        y: 30.0,
        timestamp: timestamp_after(base, 11),
    });

    let log = rig.take_log();
    assert_eq!(rig.entries_for(&log, signal_target), vec!["signal"]);
    assert_eq!(rig.entries_for(&log, independent), vec!["pan_update"]);
}

#[test]
fn new_wheel_direct_start_clears_old_candidate_and_active_tail() {
    let mut rig = latch_rig();
    let new_target = rig.leaf_ids[2];
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 14, 75.0, 30.0, base);
    let _ = rig.wheel(wheel_momentum(
        14,
        PointerMomentumPhase::Start,
        125.0,
        30.0,
        timestamp_after(base, 9),
    ));
    rig.take_log();

    let _ = rig.wheel(wheel_direct(
        15,
        PointerGestureEvent::PanZoomStart {
            x: 125.0,
            y: 30.0,
            timestamp: timestamp_after(base, 10),
        },
    ));
    rig.take_log();
    let stale = rig.wheel(wheel_momentum(
        14,
        PointerMomentumPhase::Update,
        75.0,
        30.0,
        timestamp_after(base, 11),
    ));
    assert!(stale.is_ignored());
    let _ = rig.wheel(wheel_direct(
        15,
        PointerGestureEvent::PanZoomUpdate {
            pan_delta: (1.0, 0.0),
            scale_delta: 0.0,
            x: 125.0,
            y: 30.0,
            timestamp: timestamp_after(base, 12),
        },
    ));

    assert_eq!(
        rig.entries_for(&rig.take_log(), new_target),
        vec!["pan_update"]
    );
}

#[test]
fn window_blur_clears_wheel_continuation() {
    let mut rig = latch_rig();
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 16, 75.0, 30.0, base);
    rig.take_log();
    rig.container.handle_input(InputEvent::WindowFocusLost {
        timestamp: timestamp_after(base, 9),
    });
    rig.take_log();

    let outcome = rig.wheel(wheel_momentum(
        16,
        PointerMomentumPhase::Start,
        75.0,
        30.0,
        timestamp_after(base, 10),
    ));
    assert!(outcome.is_ignored());
    assert!(rig.take_log().is_empty());
}

#[test]
fn window_leave_clears_wheel_continuation() {
    let mut rig = latch_rig();
    let base = EventTimestamp::now();
    start_and_end_wheel(&mut rig, 17, 75.0, 30.0, base);
    rig.take_log();
    rig.container.handle_input(InputEvent::MouseLeft {
        timestamp: timestamp_after(base, 9),
    });
    rig.take_log();

    let outcome = rig.wheel(wheel_momentum(
        17,
        PointerMomentumPhase::Start,
        75.0,
        30.0,
        timestamp_after(base, 10),
    ));
    assert!(outcome.is_ignored());
    assert!(rig.take_log().is_empty());
}

/// Latch 1: `gesture_target` → `route_gesture`'s target dispatch.
///
/// Start a drag on leaf `b` ([0,1]), drop sibling `a` mid-drag on a
/// content-only rebuild (no layout yet), then send another move. The
/// drag update must keep reaching `b` (now at [0,0]) — today it is
/// delivered to `c`, the new occupant of the latched indices.
#[test]
fn stale_gesture_latch_must_not_deliver_drag_to_a_different_element() {
    let mut rig = latch_rig();
    let [_, id_b, id_c] = rig.leaf_ids;

    // Press in b's slot (50..100), then move past drag slop: the
    // arena emits Press Started / Press Cancelled + Drag Started and
    // route_gesture latches gesture_target = (b, [0, 1]).
    rig.mouse_button(true, 75.0, 30.0);
    rig.mouse_move(95.0, 30.0);
    let setup = rig.take_log();
    assert!(
        rig.entries_for(&setup, id_b).contains(&"drag_started"),
        "precondition: the drag must have started on b; log: {setup:?}"
    );

    rig.drop_first_sibling_mid_interaction();

    // Next drag update routes through the latch.
    rig.mouse_move(96.0, 30.0);
    let log = rig.take_log();
    let to_c = rig.entries_for(&log, id_c);
    assert!(
        to_c.is_empty(),
        "a drag started on b (id {id_b:?}) was DELIVERED to c (id {id_c:?}) \
         through the stale gesture_target index path; c observed: {to_c:?}. \
         The latch must re-resolve by element id per event"
    );
    assert!(
        rig.entries_for(&log, id_b).contains(&"drag_updated"),
        "b is alive in the tree, so the latched drag must keep reaching b \
         at its new location; log: {log:?}"
    );

    // The release must also land on b, not the impostor.
    rig.mouse_button(false, 96.0, 30.0);
    let log = rig.take_log();
    assert!(
        rig.entries_for(&log, id_c).is_empty(),
        "the drag end leaked to c: {log:?}"
    );
    assert!(
        rig.entries_for(&log, id_b).contains(&"drag_ended"),
        "the drag end must reach b; log: {log:?}"
    );
}

/// Latch 2: `pointer_gesture_latch` →
/// `route_pointer_gesture_along_path`'s leaf-to-root walk.
///
/// Begin a trackpad pan/zoom on `b`, drop sibling `a` mid-gesture,
/// then deliver an update. Same contract as the other two latches.
#[test]
fn stale_pointer_gesture_latch_must_not_deliver_to_a_different_element() {
    let mut rig = latch_rig();
    let [_, id_b, id_c] = rig.leaf_ids;

    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let setup = rig.take_log();
    assert_eq!(
        rig.entries_for(&setup, id_b),
        vec!["pan_start"],
        "precondition: the pan/zoom must begin on b; log: {setup:?}"
    );

    rig.drop_first_sibling_mid_interaction();

    rig.pan_zoom(&PointerGestureEvent::PanZoomUpdate {
        pan_delta: (3.0, 0.0),
        scale_delta: 0.0,
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let log = rig.take_log();
    let to_c = rig.entries_for(&log, id_c);
    assert!(
        to_c.is_empty(),
        "a pan/zoom latched to b (id {id_b:?}) was DELIVERED to c (id \
         {id_c:?}) through the stale pointer_gesture_latch; c observed: \
         {to_c:?}"
    );
    assert!(
        rig.entries_for(&log, id_b).contains(&"pan_update"),
        "b is alive, so the latched pan/zoom update must keep reaching b; \
         log: {log:?}"
    );

    rig.pan_zoom(&PointerGestureEvent::PanZoomEnd {
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let log = rig.take_log();
    assert!(
        rig.entries_for(&log, id_c).is_empty(),
        "the pan/zoom end leaked to c: {log:?}"
    );
    assert!(
        rig.entries_for(&log, id_b).contains(&"pan_end"),
        "the pan/zoom end must reach b; log: {log:?}"
    );
}

/// Unreachable latch target → the interaction must CANCEL, never fall
/// back to positional delivery.
///
/// A pathological container mutates the deep child list while
/// reporting `NoChange` — `finalize_rebuild` skips the eager
/// `refresh_id_to_path`, so `path_for_id(b)` still answers b's OLD
/// path, whose leaf is now `c`. Both the fresh and the cached
/// resolutions are therefore impostors. The dispatcher must:
/// drop the latch, drive the arena's cancel transition (so the press
/// lifecycle ends and the next press starts cleanly), and deliver the
/// synthesized cancel gestures to b via the defensive full-tree walk —
/// so b's pressed/drag visual state releases — while c receives
/// nothing.
#[test]
fn unreachable_gesture_target_cancels_the_latch_and_releases_state() {
    let mut rig = latch_rig();
    let [_, id_b, id_c] = rig.leaf_ids;

    rig.mouse_button(true, 75.0, 30.0);
    rig.mouse_move(95.0, 30.0);
    let setup = rig.take_log();
    assert!(
        rig.entries_for(&setup, id_b).contains(&"drag_started"),
        "precondition: the drag must have started on b; log: {setup:?}"
    );

    // Mutate WITHOUT any change report: id_to_path keeps b's stale
    // entry [0, 1], which now resolves to c.
    rig.report_no_change.store(true, Ordering::Relaxed);
    rig.drop_first_sibling_mid_interaction();

    rig.mouse_move(96.0, 30.0);
    let log = rig.take_log();
    let to_c = rig.entries_for(&log, id_c);
    assert!(
        to_c.is_empty(),
        "the unreachable-latch fallback delivered to c (id {id_c:?}): {to_c:?}; \
         an unresolvable latch must cancel, never deliver positionally"
    );
    assert_eq!(
        rig.entries_for(&log, id_b),
        vec!["drag_cancelled"],
        "the synthesized drag cancel must reach b (found via the defensive \
         full-tree walk) so its drag state releases; log: {log:?}"
    );
    assert!(
        rig.container.gesture_target.is_none(),
        "the dead latch must be dropped"
    );
    assert!(
        !rig.container.gesture_arena.has_active_press(),
        "the arena's press lifecycle must be cancelled so the next press \
         is not swallowed by the stale one"
    );

    // The release after the cancel is dead air — nobody receives it.
    rig.mouse_button(false, 96.0, 30.0);
    let log = rig.take_log();
    assert!(
        log.is_empty(),
        "no element may receive events from the cancelled interaction; \
         log: {log:?}"
    );
}

/// Unreachable pan/zoom target: latch dropped, the synthesized
/// `PanZoomCancel` reaches the true element via the defensive walk, and
/// the impostor receives nothing.
#[test]
fn unreachable_pointer_gesture_latch_cancels_with_pan_zoom_cancel() {
    let mut rig = latch_rig();
    let [_, id_b, id_c] = rig.leaf_ids;

    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    rig.take_log();

    rig.report_no_change.store(true, Ordering::Relaxed);
    rig.drop_first_sibling_mid_interaction();

    rig.pan_zoom(&PointerGestureEvent::PanZoomUpdate {
        pan_delta: (3.0, 0.0),
        scale_delta: 0.0,
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let log = rig.take_log();
    assert!(
        rig.entries_for(&log, id_c).is_empty(),
        "the unreachable pan/zoom latch delivered to c: {log:?}"
    );
    assert_eq!(
        rig.entries_for(&log, id_b),
        vec!["pan_cancel"],
        "the synthesized pan/zoom cancel must reach b so its gesture state \
         releases; log: {log:?}"
    );
    assert!(
        rig.container.pointer_gesture_latch.is_none(),
        "the dead pan/zoom latch must be dropped"
    );
}

// ====================================================================
// Fresh signal samples and gesture starts must id-verify (audit G9)
// ====================================================================
//
// `hit_test_pointer_signal_target` returns `(id, path)` from a spatial index
// that refreshes only after layout. A content-reported child-list mutation is
// detected by the routing-id census and enters AwaitingLayout, so fresh
// stateless samples and gesture starts miss rather than combine old slots with
// new identities.

/// ContentChanged shape: the census notices shifted identity paths, so the
/// signal sample safely misses until layout.
#[test]
fn stale_window_signal_misses_when_content_change_shifted_topology() {
    let mut rig = latch_rig();

    // Shift siblings BEFORE any interaction: the spatial index still
    // holds b at indices [0,1] / x = 50..100, but c occupies them now.
    rig.drop_first_sibling_mid_interaction();

    // A fresh signal in b's stale slot.
    rig.scroll(75.0, 30.0);
    let log = rig.take_log();
    assert!(
        log.is_empty(),
        "a signal must miss while content-reported topology awaits layout; log: {log:?}",
    );
}

/// NoChange shape: the pathological container's id index is stale too
/// — both resolutions are impostors, so the fresh signal must miss.
#[test]
fn stale_window_signal_misses_when_the_entry_is_unresolvable() {
    let mut rig = latch_rig();

    rig.report_no_change.store(true, Ordering::Relaxed);
    rig.drop_first_sibling_mid_interaction();

    rig.scroll(75.0, 30.0);
    let log = rig.take_log();
    assert!(
        log.is_empty(),
        "an unverifiable signal must MISS — a wrong-target delivery is the \
         failure mode this path exists to prevent; log: {log:?}"
    );
}

/// Same ContentChanged shape for the pan/zoom channel.
#[test]
fn stale_window_pan_zoom_start_misses_when_content_change_shifted_topology() {
    let mut rig = latch_rig();

    rig.drop_first_sibling_mid_interaction();

    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let log = rig.take_log();
    assert!(
        log.is_empty(),
        "PanZoomStart must miss while content-reported topology awaits layout; log: {log:?}",
    );
    assert!(
        rig.container.pointer_gesture_latch.is_none(),
        "a safe miss must not establish a pan/zoom latch",
    );

    rig.pan_zoom(&PointerGestureEvent::PanZoomUpdate {
        pan_delta: (3.0, 0.0),
        scale_delta: 0.0,
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let log = rig.take_log();
    assert!(
        log.is_empty(),
        "an update after a missed start must remain dead air; log: {log:?}",
    );
}

/// Same NoChange / unresolvable shape for the pan/zoom channel.
#[test]
fn stale_window_pan_zoom_start_misses_when_the_entry_is_unresolvable() {
    let mut rig = latch_rig();

    rig.report_no_change.store(true, Ordering::Relaxed);
    rig.drop_first_sibling_mid_interaction();

    rig.pan_zoom(&PointerGestureEvent::PanZoomStart {
        x: 75.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    let log = rig.take_log();
    assert!(
        log.is_empty(),
        "an unverifiable PanZoomStart must MISS; log: {log:?}"
    );
    assert!(
        rig.container.pointer_gesture_latch.is_none(),
        "no latch may be established from an unverifiable hit"
    );
}
