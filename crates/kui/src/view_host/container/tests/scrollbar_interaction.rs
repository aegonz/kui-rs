use super::*;
use crate::animation::AnimationSpec;
use crate::component::{AnyElement, DirtyFlags, PointerGestureEvent};
use crate::composites::{ScrollOffset, ScrollPhysics, ScrollViewElement, ScrollbarVisibility};
use crate::input::ScrollDelta;
use crate::layout::{Axis, Length};
use crate::responsive::ResponsiveFrameSpec;
use std::time::Instant;

#[derive(Clone)]
struct OverlayLayoutProbe {
    layouts: Arc<AtomicUsize>,
}

struct OverlayLayoutProbeElement {
    id: ElementId,
    layouts: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct CancelHandlingScrollContent {
    id: ElementId,
    cancels: Arc<std::sync::Mutex<Vec<EventTimestamp>>>,
}

struct CancelHandlingScrollContentElement {
    id: ElementId,
    cancels: Arc<std::sync::Mutex<Vec<EventTimestamp>>>,
}

impl View for CancelHandlingScrollContent {
    type Element = CancelHandlingScrollContentElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CancelHandlingScrollContentElement {
            id: self.id,
            cancels: Arc::clone(&self.cancels),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.cancels = Arc::clone(&self.cancels);
        false
    }
}

impl Element for CancelHandlingScrollContentElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(300.0, 2_000.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for CancelHandlingScrollContentElement {
    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        if matches!(event, PointerGestureEvent::PanZoomCancel { .. }) {
            self.cancels.lock().unwrap().push(event.timestamp());
            // A child may own its own cleanup. The terminal pan cancellation
            // must still continue to scrollable ancestors on the latched path.
            EventOutcome::handled()
        } else {
            EventOutcome::ignored()
        }
    }
}

impl View for OverlayLayoutProbe {
    type Element = OverlayLayoutProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        OverlayLayoutProbeElement {
            id: ElementId::new(),
            layouts: Arc::clone(&self.layouts),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.layouts = Arc::clone(&self.layouts);
        false
    }
}

impl Element for OverlayLayoutProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layouts.fetch_add(1, Ordering::Relaxed);
        constraints.constrain(Size::new(160.0, 32.0))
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

fn mounted_scroll_view(container: &ViewContainer) -> &ScrollViewElement {
    fn find(node: &dyn AnyElement) -> Option<&ScrollViewElement> {
        if let Some(scroll_view) = node.as_any().downcast_ref::<ScrollViewElement>() {
            return Some(scroll_view);
        }
        node.children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }

    container
        .reconciler
        .root()
        .and_then(find)
        .expect("mounted test tree should contain a ScrollViewElement")
}

fn scroll_offset(container: &ViewContainer) -> ScrollOffset {
    mounted_scroll_view(container).scroll_offset()
}

fn popup_bounds(container: &ViewContainer) -> Rect {
    container.overlay_layer().expect("overlay layer").entries()[0]
        .bounds
        .expect("popup laid out")
}

fn wheel_scroll(x: f64, y: f64, px: f32, py: f32) -> PointerSignalEvent {
    wheel_scroll_at(x, y, px, py, Instant::now())
}

fn wheel_scroll_at(x: f64, y: f64, px: f32, py: f32, instant: Instant) -> PointerSignalEvent {
    PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x, y },
        x: px,
        y: py,
        timestamp: EventTimestamp {
            instant,
            received: instant,
            tick: 0,
        },
    }
}

fn flick_mounted_scroll_view(container: &mut ViewContainer, x: f32, y: f32) {
    let start = Instant::now();
    container.handle_pointer_gesture_input(PointerGestureEvent::PanZoomStart {
        x,
        y,
        timestamp: EventTimestamp {
            instant: start,
            received: start,
            tick: 0,
        },
    });
    for i in 0..5_u64 {
        container.handle_pointer_gesture_input(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, -80.0),
            scale_delta: 0.0,
            x,
            y,
            timestamp: EventTimestamp {
                instant: start + Duration::from_millis(i * 16),
                received: start + Duration::from_millis(i * 16),
                tick: i,
            },
        });
    }
    container.handle_pointer_gesture_input(PointerGestureEvent::PanZoomEnd {
        x,
        y,
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(80),
            received: start + Duration::from_millis(80),
            tick: 80,
        },
    });
    assert!(
        mounted_scroll_view(container).is_momentum_active(),
        "mounted flick fixture must leave momentum active",
    );
}

fn mouse_press(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn mouse_release(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn mouse_moved(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseMoved {
        x,
        y,
        timestamp: EventTimestamp::now(),
    }
}

/// Mounted host-routing coverage for scrollbar drag. Press, move, and release
/// all travel through `ViewContainer::handle_input`, exercising the same
/// hit-test, routed-delivery, and PointerSession path as production.
#[test]
fn mounted_scrollbar_thumb_drag_via_handle_input() {
    let (handle, tx) = test_runtime_and_channel();
    // Tall content (300×2000) inside a 300×200 viewport with an
    // always-visible scrollbar so the thumb is hit-testable from the
    // first frame.
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();
    let full_before_drag = container.full_relayout_passes();

    // The scrollbar runs along the right edge — thumb starts at top
    // since scroll_offset.y = 0. Press 4 px below the thumb origin so
    // the grab_offset is non-zero and we can verify it's preserved.
    let thumb_top = 0.0_f32;
    let press_x = 300.0 - 4.0;
    let press_y = thumb_top + 4.0;
    container.handle_input(mouse_press(press_x, press_y));
    assert!(
        !container.needs_full_relayout,
        "attributed thumb press must not request a full relayout",
    );
    // Drag down 30 px: track travel = 200 - default 24 px minimum thumb;
    // max_y = 1800, so scroll_offset.y = 30 / 176 * 1800 ≈ 306.82.
    container.handle_input(mouse_moved(press_x, press_y + 30.0));
    assert!(
        !container.needs_full_relayout,
        "attributed drag move must not request a full relayout",
    );
    container.handle_input(mouse_release(press_x, press_y + 30.0));
    assert!(
        !container.needs_full_relayout,
        "attributed drag end must not request a full relayout",
    );
    assert_eq!(
        container.scheduler.registration_stats().layout,
        0,
        "scrollbar visual animators must use attributed layout marks",
    );
    // Production drains the whole input batch before laying out. BeginDrag,
    // SetOffset, and EndDrag must therefore survive together until this one
    // pass rather than overwriting each other in a single pending slot.
    container.layout();
    let offset = scroll_offset(&container);
    let expected = 30.0 / (200.0 - 24.0) * 1_800.0;
    assert!(
        (offset.y - expected).abs() < 1.0,
        "one batched press/move/release must preserve the final thumb offset; got {offset:?}",
    );
    assert_eq!(
        container.full_relayout_passes(),
        full_before_drag,
        "a scrollbar drag should incrementally relayout its owning scroll surface",
    );
}

#[test]
fn mounted_scrollbar_track_click_schedules_and_applies_page_step() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();
    let full_before_page = container.full_relayout_passes();

    // The thumb occupies the top ~20 px. Pressing well below it queues a
    // one-viewport PageStep on the scrollbar child itself.
    let slot_x = 300.0 - 4.0;
    container.handle_input(mouse_press(slot_x, 100.0));
    assert!(
        container.needs_layout(),
        "track paging must schedule the layout pass that consumes PageStep"
    );
    container.layout();

    assert_eq!(scroll_offset(&container), ScrollOffset::new(0.0, 200.0));
    assert_eq!(
        container.full_relayout_passes(),
        full_before_page,
        "a track page-step should incrementally relayout its owning scroll surface",
    );
}

#[test]
fn mounted_vertical_track_pages_up_and_clamps_at_both_extents() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .physics(ScrollPhysics::disabled())
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let slot_x = 300.0 - 4.0;
    container.handle_pointer_signal_input(wheel_scroll(0.0, -900.0, 50.0, 50.0));
    assert_eq!(scroll_offset(&container), ScrollOffset::new(0.0, 900.0));

    container.handle_input(mouse_press(slot_x, 1.0));
    assert!(
        container.needs_layout(),
        "page-up must queue work for the owning ScrollView layout",
    );
    container.layout();
    assert_eq!(scroll_offset(&container), ScrollOffset::new(0.0, 700.0));

    container.handle_pointer_signal_input(wheel_scroll(0.0, 650.0, 50.0, 50.0));
    assert_eq!(scroll_offset(&container), ScrollOffset::new(0.0, 50.0));
    container.handle_input(mouse_press(slot_x, 1.0));
    assert!(container.needs_layout());
    container.layout();
    assert_eq!(
        scroll_offset(&container),
        ScrollOffset::ZERO,
        "page-up from less than one viewport must clamp at zero",
    );

    container.handle_pointer_signal_input(wheel_scroll(0.0, -1750.0, 50.0, 50.0));
    assert_eq!(scroll_offset(&container), ScrollOffset::new(0.0, 1750.0));
    container.handle_input(mouse_press(slot_x, 199.0));
    assert!(container.needs_layout());
    container.layout();
    assert_eq!(
        scroll_offset(&container),
        ScrollOffset::new(0.0, 1800.0),
        "page-down from less than one viewport below the end must clamp at max",
    );
}

#[test]
fn mounted_horizontal_scrollbar_drag_and_track_click_follow_x_axis() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::horizontal(RectView::new().fill(Color::RED).size(2000.0, 100.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(200.0, 100.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 100.0));
    container.rebuild();
    container.layout();

    let slot_y = 100.0 - 4.0;
    container.handle_input(mouse_press(4.0, slot_y));
    assert!(container.interaction_state().current_session().is_some());
    assert!(container.needs_layout());
    container.layout();

    container.handle_input(mouse_moved(34.0, slot_y));
    assert!(container.needs_layout());
    container.layout();
    let expected = 30.0 / (200.0 - 24.0) * 1_800.0;
    assert!(
        (scroll_offset(&container).x - expected).abs() < 1.0,
        "horizontal thumb drag must update x offset; got {:?}",
        scroll_offset(&container),
    );
    container.handle_input(mouse_release(34.0, slot_y));
    assert!(container.needs_layout());
    container.layout();
    assert!(container.interaction_state().current_session().is_none());

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::horizontal(RectView::new().fill(Color::RED).size(2000.0, 100.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(200.0, 100.0),
        )
    });
    let mut paging = ViewContainer::new(view_factory, handle, tx);
    paging.resize(Size::new(200.0, 100.0));
    paging.rebuild();
    paging.layout();

    paging.handle_input(mouse_press(100.0, slot_y));
    assert!(paging.needs_layout());
    paging.layout();
    assert_eq!(scroll_offset(&paging), ScrollOffset::new(200.0, 0.0));

    paging.handle_input(mouse_press(1.0, slot_y));
    assert!(paging.needs_layout());
    paging.layout();
    assert_eq!(
        scroll_offset(&paging),
        ScrollOffset::ZERO,
        "a track click left of the thumb must page toward zero",
    );
}

#[test]
fn non_scrollable_scrollbar_axis_falls_through_to_interactive_child() {
    let clicks = Arc::new(AtomicUsize::new(0));
    let clicks_for_factory = Arc::clone(&clicks);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        let clicks = Arc::clone(&clicks_for_factory);
        Box::new(
            ScrollView::vertical(
                Button::text("Fits")
                    .on_click(move || {
                        clicks.fetch_add(1, Ordering::SeqCst);
                    })
                    .fixed_size(300.0, 100.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Always),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    container.handle_input(mouse_press(296.0, 50.0));
    assert_eq!(
        mounted_scroll_view(&container).scrollbar_drag_axis(),
        None,
        "a non-scrollable scrollbar must not start a scrollbar drag",
    );
    container.handle_input(mouse_release(296.0, 50.0));
    assert_eq!(
        clicks.load(Ordering::SeqCst),
        1,
        "the interactive child under a non-scrollable slot must receive the click",
    );
}

#[test]
fn mounted_scrollbar_release_schedules_end_drag_before_next_wheel_frame() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let thumb_x = 300.0 - 4.0;
    container.handle_input(mouse_press(thumb_x, 4.0));
    assert!(
        container.interaction_state().current_session().is_some(),
        "the ScrollbarElement press must start a pointer session",
    );
    assert!(container.needs_layout());
    container.layout();
    assert_eq!(
        mounted_scroll_view(&container).scrollbar_drag_axis(),
        Some(Axis::Vertical),
    );

    let before_drag_wheel = scroll_offset(&container);
    let drag_wheel = container.handle_pointer_signal_input(wheel_scroll(0.0, -20.0, 50.0, 50.0));
    assert!(
        drag_wheel.is_handled(),
        "wheel input during an active scrollbar session must not chain outward",
    );
    assert_eq!(
        scroll_offset(&container),
        before_drag_wheel,
        "wheel input must not move the surface while its thumb is being dragged",
    );

    container.handle_input(mouse_moved(thumb_x, 34.0));
    assert!(container.needs_layout());
    container.layout();
    let dragged = scroll_offset(&container);
    assert!(dragged.y > 0.0);

    container.handle_input(mouse_release(thumb_x, 34.0));
    assert!(
        container.needs_layout(),
        "session end must propagate the drag handler's layout invalidation"
    );
    container.layout();
    assert!(container.interaction_state().current_session().is_none());
    assert_eq!(mounted_scroll_view(&container).scrollbar_drag_axis(), None);

    let outcome = container.handle_pointer_signal_input(wheel_scroll(0.0, -20.0, thumb_x, 34.0));
    assert!(
        outcome.is_handled(),
        "wheel input should no longer be drag-gated"
    );
    assert!(scroll_offset(&container).y > dragged.y);
}

#[test]
fn mounted_scrollbar_drag_uses_exclusive_session_without_pointer_capture() {
    use crate::component::AnyView;
    use crate::input::CursorStyle;
    use crate::interaction::SessionRouting;

    let row_clicks = Arc::new(AtomicUsize::new(0));
    let row_clicks_for_factory = Arc::clone(&row_clicks);
    let revision = Observable::new(0_u32);
    let revision_for_factory = revision.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _revision = ctx.read(&revision_for_factory);
            let rows: Vec<Box<dyn AnyView>> = (0..30)
                .map(|i| {
                    let row_clicks = Arc::clone(&row_clicks_for_factory);
                    Box::new(Button::text(format!("Row {i}")).on_click(move || {
                        row_clicks.fetch_add(1, Ordering::SeqCst);
                    })) as Box<dyn AnyView>
                })
                .collect();
            ScrollView::vertical(VStack::new(rows))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0)
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let thumb_x = 300.0 - 4.0;
    container.handle_input(mouse_press(thumb_x, 4.0));
    let session = container
        .interaction_state()
        .current_session()
        .expect("thumb press must start a pointer session");
    let session_id = session.id;
    assert_eq!(session.routing, SessionRouting::Exclusive);
    assert_eq!(session.cursor_lock, Some(CursorStyle::Default));
    assert!(container.interaction_state().captured().is_none());

    revision.set(1);
    assert!(
        container.rebuild(),
        "the session invariant must be checked across a real reactive reconcile",
    );
    container.layout();
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|current| current.id),
        Some(session_id),
        "the host-owned session must survive rebuild and layout",
    );

    container.handle_input(mouse_moved(50.0, 34.0));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|current| current.id),
        Some(session_id),
        "off-slot movement must stay with the same session",
    );
    assert!(container.interaction_state().captured().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
        "exclusive scrollbar ownership must pin the cursor off-slot",
    );
    container.layout();

    let owner_id = Element::element_id(mounted_scroll_view(&container));
    let outcome = container.handle_input_outcome(mouse_release(50.0, 34.0));
    assert!(outcome.is_handled());
    assert!(outcome.needs_layout());
    assert_eq!(outcome.layout_target, Some(owner_id));
    assert!(!container.interaction_state().has_session());
    assert!(container.interaction_state().captured().is_none());
    container.layout();
    assert_eq!(mounted_scroll_view(&container).scrollbar_drag_axis(), None);
    assert_eq!(row_clicks.load(Ordering::SeqCst), 0);
}

/// Hovering the scrollbar slot wakes a faded-out Auto-mode bar — the
/// hot zone is permanently reactive in the spatial index so the
/// pointer reaches `ScrollbarElement::on_event(MouseMoved)` even when the
/// bar is currently invisible. Matches macOS overlay-scrollbar feel.
#[test]
fn hover_in_scrollbar_slot_wakes_faded_bar() {
    let (handle, tx) = test_runtime_and_channel();
    // Auto visibility (default) — the bar is faded out at rest.
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // Hover at content area first, well away from the scrollbar slot,
    // to make sure no recent activity is keeping the bar lit.
    container.handle_input(mouse_moved(50.0, 100.0));

    // Hover the scrollbar slot. The press shouldn't fire — only a
    // MouseMoved that targets ScrollbarElement. The hot zone is reserved
    // even when the bar is faded out, so the next press at the
    // thumb pixel starts a drag (no need to scroll first).
    let slot_x = 300.0 - 4.0;
    // Thumb at scroll_offset=0 spans y=0..20 (viewport 200, content
    // 2000, visible_ratio 0.1, thumb_height 20).
    let thumb_y = 4.0;
    container.handle_input(mouse_moved(slot_x, thumb_y));
    // Hover is passive and must not start pointer ownership.
    assert!(container.interaction_state().current_session().is_none());
    assert!(container.interaction_state().captured().is_none());
    container.handle_input(mouse_press(slot_x, thumb_y));
    assert!(
        container.interaction_state().current_session().is_some(),
        "after hovering the slot, a press there must start a drag",
    );
    assert!(container.interaction_state().captured().is_none());
    container.handle_input(mouse_release(slot_x, thumb_y));
}

#[test]
fn mounted_scrollbar_hover_enters_and_host_synthesizes_leave() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();
    assert!(!mounted_scroll_view(&container).scrollbar_hover());

    container.handle_input(mouse_moved(296.0, 30.0));
    assert!(
        container.needs_layout(),
        "ScrollbarElement hover enter must schedule its owning ScrollView",
    );
    container.layout();
    assert!(mounted_scroll_view(&container).scrollbar_hover());

    container.handle_input(mouse_moved(20.0, 30.0));
    assert!(
        container.needs_layout(),
        "the host-synthesized MouseLeft must schedule hover cleanup",
    );
    container.layout();
    assert!(
        !mounted_scroll_view(&container).scrollbar_hover(),
        "leaving the scrollbar target must clear hover without parent forwarding",
    );
}

#[test]
fn mounted_thumb_press_during_momentum_starts_session_and_cancels_ballistic_motion() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    flick_mounted_scroll_view(&mut container, 50.0, 50.0);
    let thumb = mounted_scroll_view(&container)
        .vertical_thumb_bounds(Rect::from_xywh(0.0, 0.0, 300.0, 200.0))
        .expect("overflowing vertical surface must expose a thumb");
    container.handle_input(mouse_press(thumb.center().x, thumb.center().y));
    assert!(container.interaction_state().current_session().is_some());
    assert!(container.needs_layout());
    container.layout();

    assert_eq!(
        mounted_scroll_view(&container).scrollbar_drag_axis(),
        Some(Axis::Vertical),
        "BeginDrag must become the active scrollbar interaction",
    );
    assert!(
        !mounted_scroll_view(&container).is_momentum_active(),
        "starting a thumb session must cancel in-flight ballistic motion",
    );

    container.handle_input(mouse_release(thumb.center().x, thumb.center().y));
    assert!(container.needs_layout());
    container.layout();
    assert!(container.interaction_state().current_session().is_none());
    assert_eq!(mounted_scroll_view(&container).scrollbar_drag_axis(), None);
}

#[test]
fn exclusive_thumb_promotion_cancels_full_latched_pan_path_before_drag() {
    let (handle, tx) = test_runtime_and_channel();
    let content_id = ElementId::new();
    let cancels = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cancels_for_view = Arc::clone(&cancels);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            ScrollView::vertical(CancelHandlingScrollContent {
                id: content_id,
                cancels: Arc::clone(&cancels_for_view),
            })
            .physics(ScrollPhysics {
                rubber_band: true,
                max_overscroll: 100.0,
                ..ScrollPhysics::default()
            })
            .scrollbar_visibility(ScrollbarVisibility::Always)
            .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();
    let start = Instant::now();

    let _ = container.handle_pointer_gesture_input(PointerGestureEvent::PanZoomStart {
        x: 50.0,
        y: 50.0,
        timestamp: EventTimestamp {
            instant: start,
            received: start,
            tick: 100,
        },
    });
    assert!(
        container
            .handle_pointer_gesture_input(PointerGestureEvent::PanZoomUpdate {
                pan_delta: (0.0, 50.0),
                scale_delta: 0.0,
                x: 50.0,
                y: 50.0,
                timestamp: EventTimestamp {
                    instant: start + Duration::from_millis(16),
                    received: start + Duration::from_millis(16),
                    tick: 101,
                },
            })
            .is_handled(),
    );
    assert!(
        scroll_offset(&container).y < 0.0,
        "precondition: rubber band"
    );
    assert!(container.pointer_gesture_latch.is_some());
    assert_eq!(
        container.pending_translation_for_id(content_id),
        Some(Point::new(0.0, 50.0)),
    );

    let press_timestamp = EventTimestamp {
        instant: start + Duration::from_millis(32),
        received: start + Duration::from_millis(32),
        tick: 102,
    };
    let outcome = container.handle_input_outcome(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 296.0,
        y: 4.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: press_timestamp,
    });

    let delivered = cancels.lock().unwrap();
    assert_eq!(delivered.len(), 1, "child cleanup runs exactly once");
    assert_eq!(delivered[0].tick, press_timestamp.tick);
    assert_eq!(delivered[0].instant, press_timestamp.instant);
    drop(delivered);
    assert!(
        container.pointer_gesture_latch.is_none(),
        "exclusive promotion must clear the pan latch before install",
    );
    assert_eq!(scroll_offset(&container).y, 0.0);
    assert_eq!(
        Element::cached_child_bounds(mounted_scroll_view(&container))[0]
            .origin
            .y,
        0.0,
    );
    assert!(!mounted_scroll_view(&container).is_momentum_active());
    assert!(container.interaction_state().has_session());
    assert!(outcome.needs_layout());
    assert_eq!(
        outcome.layout_target,
        Some(Element::element_id(mounted_scroll_view(&container))),
    );
    assert_eq!(
        outcome.translated_subtree, None,
        "thumb layout plus cancel translation must conservatively drop singular attribution",
    );

    container.layout();
    assert_eq!(
        mounted_scroll_view(&container).scrollbar_drag_axis(),
        Some(Axis::Vertical),
    );
    let blur_outcome = container.handle_input_outcome(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(48),
            received: start + Duration::from_millis(48),
            tick: 103,
        },
    });
    assert!(blur_outcome.is_handled());
    container.layout();
    assert!(!container.interaction_state().has_session());
    assert!(container.pointer_gesture_latch.is_none());
    assert_eq!(mounted_scroll_view(&container).scrollbar_drag_axis(), None);
    assert_eq!(scroll_offset(&container).y, 0.0);
    assert!(!mounted_scroll_view(&container).is_momentum_active());
}

#[test]
fn mounted_track_click_cancels_active_momentum() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    flick_mounted_scroll_view(&mut container, 50.0, 50.0);
    let thumb = mounted_scroll_view(&container)
        .vertical_thumb_bounds(Rect::from_xywh(0.0, 0.0, 300.0, 200.0))
        .expect("overflowing vertical surface must expose a thumb");
    let track_y = if thumb.bottom() + 1.0 < 200.0 {
        199.0
    } else {
        1.0
    };
    container.handle_input(mouse_press(296.0, track_y));
    assert!(
        container.interaction_state().current_session().is_none(),
        "a track page-step must not start a thumb session",
    );
    assert!(container.needs_layout());
    container.layout();
    assert!(
        !mounted_scroll_view(&container).is_momentum_active(),
        "a mounted track page-step must cancel in-flight momentum",
    );
}

/// Once a drag starts, the scrollbar's current pointer ownership pins the
/// visual + behavioural "active" state regardless of cursor position. The user can
/// drag the cursor anywhere on screen and the drag continues with
/// the thumb in its expanded state. This test verifies the exclusive
/// session survives a far-off-slot move without pointer capture.
#[test]
fn mounted_scrollbar_thumb_remains_active_during_off_slot_drag() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let thumb_x = 300.0 - 4.0;
    container.handle_input(mouse_press(thumb_x, 4.0));
    let session_id = container
        .interaction_state()
        .current_session()
        .expect("thumb press must start a session")
        .id;
    assert!(container.interaction_state().captured().is_none());

    // Drag cursor far off the slot — left edge of viewport, well
    // outside the scrollbar's x range. Session ownership must hold.
    container.handle_input(mouse_moved(20.0, 100.0));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(session_id),
        "session must survive cursor leaving the scrollbar slot",
    );
    assert!(container.interaction_state().captured().is_none());

    // And further: cursor below the viewport, also outside.
    container.handle_input(mouse_moved(20.0, 5000.0));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(session_id),
        "session must survive cursor leaving the entire viewport",
    );

    container.handle_input(mouse_release(20.0, 5000.0));
    assert!(
        container.interaction_state().current_session().is_none(),
        "release at any position must end the session",
    );
    assert!(container.interaction_state().captured().is_none());
}

/// Press at scrollbar slot pixels over a descendant Button: the
/// `ScrollbarElement` is the positional target and stops propagation, so the
/// Button never receives the press → its `on_click` callback does not
/// fire even though the cursor was visually inside the Button.
///
/// This is what makes the search dropdown safe: dragging the
/// scrollbar can't accidentally select a row.
#[test]
fn scrollbar_session_does_not_tap_underlying_row_on_nearby_release() {
    use crate::component::AnyView;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let click_count = Arc::new(AtomicUsize::new(0));
    let (handle, tx) = test_runtime_and_channel();
    let click_count_for_factory = click_count.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let counter = click_count_for_factory.clone();
        let rows: Vec<Box<dyn AnyView>> = (0..30)
            .map(|i| {
                let counter = counter.clone();
                Box::new(Button::text(format!("Row {i}")).on_click(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                })) as Box<dyn AnyView>
            })
            .collect();
        Box::new(
            ScrollView::vertical(VStack::new(rows))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // The release is 9 px from the press: within the arena's 10 px Tap
    // slop, but just outside the scrollbar slot and over the row Button.
    // Exclusive-session promotion must have reset the press arena so this
    // release cannot synthesize a Tap for the underlying row.
    let slot_x = 296.0;
    let thumb_y = 4.0;
    container.handle_input(mouse_press(slot_x, thumb_y));
    assert!(container.interaction_state().current_session().is_some());
    assert!(container.interaction_state().captured().is_none());
    container.handle_input(mouse_release(287.0, thumb_y));

    assert_eq!(
        click_count.load(Ordering::SeqCst),
        0,
        "press at scrollbar slot must not fire the Button's on_click",
    );
    assert!(container.interaction_state().current_session().is_none());
    assert!(container.interaction_state().captured().is_none());
    assert!(!container.gesture_arena.has_active_press());
    assert!(container.gesture_target.is_none());
    assert!(container.long_press_deadline_armed.is_none());
    assert!(container.long_press_timer.is_none());
}

/// Counterpart to the previous test: a press OUTSIDE the scrollbar
/// slot must reach the descendant Button normally. This proves the
/// scrollbar target's hit region does not over-reach.
#[test]
fn scrollbar_press_outside_slot_passes_to_descendant_button() {
    use crate::component::AnyView;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let click_count = Arc::new(AtomicUsize::new(0));
    let (handle, tx) = test_runtime_and_channel();
    let click_count_for_factory = click_count.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let counter = click_count_for_factory.clone();
        let rows: Vec<Box<dyn AnyView>> = (0..30)
            .map(|i| {
                let counter = counter.clone();
                Box::new(Button::text(format!("Row {i}")).on_click(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                })) as Box<dyn AnyView>
            })
            .collect();
        Box::new(
            ScrollView::vertical(VStack::new(rows))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // Press + release on the row body, well away from the slot.
    let body_x = 50.0;
    let body_y = 8.0;
    container.handle_input(mouse_press(body_x, body_y));
    container.handle_input(mouse_release(body_x, body_y));

    assert_eq!(
        click_count.load(Ordering::SeqCst),
        1,
        "press outside the scrollbar slot must reach the Button \
         so its on_click fires on release",
    );
}

/// Regression test for the user's actual repro: clicking the
/// auto-mode scrollbar inside client-app's search dropdown
/// dismissed the popup. Root cause: focus update ran *before* the
/// three-phase walk, so a press at scrollbar pixels (where the
/// deepest spatial-index hit is a focusable descendant Button)
/// transferred focus from the anchor TextField to the Button — the
/// search popup was gated on the TextField's focus and disappeared.
///
/// With focus update now gated on `!result.stops_propagation()`, the
/// targeted `ScrollbarElement` outcome suppresses the focus shift and
/// the anchor stays focused.
#[test]
fn scrollbar_targeted_press_does_not_shift_focus() {
    use crate::component::AnyView;
    let (handle, tx) = test_runtime_and_channel();
    // Tree: VStack with a TextField on top and a ScrollView below
    // containing fill-width focusable Buttons. Mirrors client-app's
    // search dropdown: focusable anchor + scrollable list of
    // focusable rows.
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                let rows: Vec<Box<dyn AnyView>> = (0..30)
                    .map(|i| {
                        Box::new(Button::text(format!("Row {i}")).fill_width()) as Box<dyn AnyView>
                    })
                    .collect();
                Box::new(VStack::new((
                    TextField::new(value).frame_size(300.0, 40.0),
                    ScrollView::vertical(VStack::new(rows))
                        .scrollbar_visibility(ScrollbarVisibility::Always)
                        .frame_size(300.0, 200.0),
                )))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 300.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // Click the TextField to focus it.
    container.handle_input(mouse_press(150.0, 20.0));
    container.handle_input(mouse_release(150.0, 20.0));
    let text_field_focus = container
        .interaction_state()
        .focused()
        .expect("TextField click should focus the field");

    // Press inside the ScrollView's scrollbar slot. The deepest
    // spatial-index hit is the descendant Button (full-width row),
    // which is focusable. Without the fix, focus would shift to
    // the Button. With the fix, ScrollbarElement is the target and its
    // StopPropagation outcome suppresses the focus update.
    let slot_x = 300.0 - 4.0;
    // Buttons in the ScrollView start at y ≈ 40 (TextField height).
    // Pick a y inside the first Button row that is also inside the
    // scrollbar's thumb range so the exclusive session starts.
    let press_y = 44.0;
    container.handle_input(mouse_press(slot_x, press_y));

    assert!(
        container.interaction_state().current_session().is_some(),
        "ScrollbarElement press must start a drag",
    );
    assert!(container.interaction_state().captured().is_none());
    assert_eq!(
        container.interaction_state().focused(),
        Some(text_field_focus),
        "scrollbar press inside a focusable descendant must NOT shift \
         focus away from the anchor TextField — the scrollbar target outcome \
         should suppress the focus update",
    );

    container.handle_input(mouse_release(slot_x, press_y));
    // After release, the exclusive session ends but focus remains on the
    // TextField because the release never routes to the underlying row.
    assert_eq!(
        container.interaction_state().focused(),
        Some(text_field_focus),
        "release must not retroactively shift focus",
    );
}

/// Regression test for the second pre-walk side-effect: bounds-based
/// non-blocking-overlay dismissal. With the move + gate, a press
/// inside a popup that targets its inner `ScrollbarElement` must not request
/// popup dismissal.
///
/// In this test the press is *inside* popup bounds, so the bounds
/// check on its own would not request dismissal — the test still
/// confirms both gates are wired correctly: `on_dismiss` must not
/// fire as a side-effect of starting a scrollbar drag.
#[test]
fn scrollbar_targeted_press_does_not_dismiss_popup() {
    use crate::component::AnyView;
    let dismissed = Arc::new(AtomicBool::new(false));
    let (handle, tx) = test_runtime_and_channel();
    let dismissed_for_factory = Arc::clone(&dismissed);
    let view_factory: ViewFactory = Box::new(move || {
        let on_dismiss_flag = Arc::clone(&dismissed_for_factory);
        Box::new(
            TextView::new("Search")
                .frame_size(120.0, 30.0)
                .with_popup(true, || {
                    let rows: Vec<Box<dyn AnyView>> = (0..30)
                        .map(|i| {
                            Box::new(Button::text(format!("Row {i}")).fill_width())
                                as Box<dyn AnyView>
                        })
                        .collect();
                    ScrollView::vertical(VStack::new(rows))
                        .scrollbar_visibility(ScrollbarVisibility::Always)
                        .frame_size(300.0, 200.0)
                })
                .on_dismiss(move || on_dismiss_flag.store(true, Ordering::SeqCst)),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "popup must be active before the scrollbar press",
    );

    // Find the popup's bounds so the press lands inside it at the
    // scrollbar slot.
    let popup_bounds = container
        .overlay_layer()
        .expect("layer")
        .entries()
        .first()
        .and_then(|e| e.bounds)
        .expect("popup must have measured bounds after layout");

    let slot_x = popup_bounds.origin.x + popup_bounds.size.width - 4.0;
    let slot_y = popup_bounds.origin.y + 4.0;
    container.handle_input(mouse_press(slot_x, slot_y));

    assert!(
        container.interaction_state().current_session().is_some(),
        "press in scrollbar slot must start a drag",
    );
    assert!(container.interaction_state().captured().is_none());
    assert!(
        !dismissed.load(Ordering::SeqCst),
        "scrollbar press inside a popup must NOT trigger the popup's \
         on_dismiss — the scrollbar target outcome must suppress the \
         pointer-driven dismissal request",
    );

    container.handle_input(mouse_release(slot_x, slot_y));
    assert!(
        !dismissed.load(Ordering::SeqCst),
        "release on the scrollbar must also not trigger dismissal",
    );
}

#[test]
fn scoped_popup_width_is_stable_on_attributed_scrollbar_hover() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            TextView::new("anchor")
                .frame_size(240.0, 30.0)
                .with_popup(true, || {
                    let rows: Vec<Box<dyn AnyView>> = (0..20)
                        .map(|i| {
                            Box::new(Button::text(format!("Row {i}")).fill_width())
                                as Box<dyn AnyView>
                        })
                        .collect();
                    ScrollView::vertical(VStack::new(rows))
                        .scrollbar_visibility(ScrollbarVisibility::Auto)
                        .max_height(200.0)
                        .fill_width()
                        .animated_size(AnimationSpec::ease_out(Duration::from_millis(180)))
                        .responsive_frame(
                            ResponsiveFrameSpec::default().width(Length::Percent(1.0)),
                        )
                }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    let before = popup_bounds(&container);
    assert!((before.width() - 240.0).abs() < 0.5);
    let full_before_hover = container.full_relayout_passes();

    container.handle_input(mouse_moved(before.right() - 4.0, before.top() + 4.0));
    assert!(!container.needs_full_relayout);
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before_hover,
        "attributed overlay hover must stay on the incremental layout path",
    );

    let first_hover_frame = popup_bounds(&container);
    assert!(
        (first_hover_frame.width() - 240.0).abs() < 0.5,
        "first scrollbar-hover frame should stay 240 points wide, got {}",
        first_hover_frame.width(),
    );
}

#[test]
fn scoped_popup_hover_preserves_clean_overlay_island_cache_hits() {
    let second_layouts = Arc::new(AtomicUsize::new(0));
    let second_layouts_for_factory = Arc::clone(&second_layouts);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        let second_layouts_for_popup = Arc::clone(&second_layouts_for_factory);
        Box::new(HStack::new((
            TextView::new("scrolling anchor")
                .frame_size(240.0, 30.0)
                .with_popup(true, || {
                    let rows: Vec<Box<dyn AnyView>> = (0..20)
                        .map(|i| {
                            Box::new(Button::text(format!("Row {i}")).fill_width())
                                as Box<dyn AnyView>
                        })
                        .collect();
                    ScrollView::vertical(VStack::new(rows))
                        .scrollbar_visibility(ScrollbarVisibility::Auto)
                        .max_height(200.0)
                        .fill_width()
                        .animated_size(AnimationSpec::ease_out(Duration::from_millis(180)))
                        .responsive_frame(
                            ResponsiveFrameSpec::default().width(Length::Percent(1.0)),
                        )
                }),
            TextView::new("clean anchor")
                .frame_size(160.0, 30.0)
                .with_popup(true, move || OverlayLayoutProbe {
                    layouts: Arc::clone(&second_layouts_for_popup),
                }),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("overlay layer");
    assert_eq!(layer.entries().len(), 2, "both popup islands must mount");
    let first_bounds = layer.entries()[0].bounds.expect("first popup laid out");
    let second_before = second_layouts.load(Ordering::Relaxed);
    assert!(
        second_before > 0,
        "second overlay probe must lay out initially"
    );
    let full_before_hover = container.full_relayout_passes();

    container.handle_input(mouse_moved(
        first_bounds.right() - 4.0,
        first_bounds.top() + 4.0,
    ));
    assert!(
        container.needs_layout(),
        "first popup scrollbar hover must dirty its layout island"
    );
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before_hover,
        "foreign-island deferral must not become a full relayout",
    );
    assert_eq!(
        second_layouts.load(Ordering::Relaxed),
        second_before,
        "hovering the first popup scrollbar must leave the clean second overlay cache-hit",
    );
}

#[test]
fn unregistered_foreign_layout_root_uses_full_relayout_fallback() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(RectView::new().frame_size(120.0, 40.0)));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let main_root = container
        .reconciler
        .root()
        .expect("mounted container has a root")
        .element_id();
    let (_, main_depth) = container
        .layout_owner
        .node_topology(main_root)
        .expect("initial layout records the main root");
    let unregistered_root = ElementId::new();
    container
        .layout_owner
        .set_node(unregistered_root, None, 0, true);
    container
        .layout_owner
        .set_node(main_root, Some(unregistered_root), main_depth, true);
    container.layout_owner.mark_needs_layout(main_root);
    container.needs_layout = true;
    let full_before = container.full_relayout_passes();

    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before + 1,
        "a live boundary under an unregistered foreign root must use the sound full-layout fallback",
    );
}

/// Regression test confirming the dismissal *move* didn't break the
/// standard "click outside popup dismisses it" case. With the
/// dismissal request now placed after `route_three_phase` and
/// gated on the outcome, an un-captured press far outside the
/// popup must still fire the dismissal callback.
#[test]
fn press_outside_popup_still_dismisses_when_no_capture() {
    let dismissed = Arc::new(AtomicBool::new(false));
    let (handle, tx) = test_runtime_and_channel();
    let dismissed_for_factory = Arc::clone(&dismissed);
    let view_factory: ViewFactory = Box::new(move || {
        let on_dismiss_flag = Arc::clone(&dismissed_for_factory);
        Box::new(
            TextView::new("Anchor")
                .frame_size(120.0, 30.0)
                .with_popup(true, || TextView::new("AAPL").frame_size(160.0, 32.0))
                .on_dismiss(move || on_dismiss_flag.store(true, Ordering::SeqCst)),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Press at a position obviously outside the popup and the
    // anchor — bottom-right corner of the window. No element
    // captures here, so the dismissal request must fire.
    container.handle_input(mouse_press(700.0, 500.0));
    assert!(
        dismissed.load(Ordering::SeqCst),
        "outside click without any capture-phase claim must still \
         dismiss the popup",
    );
}

/// Regression test confirming the focus-update *move* didn't break
/// the standard "press on a focusable element shifts focus to it"
/// case. With focus update now placed after `route_three_phase`
/// and gated on the outcome, an un-captured press on a focusable
/// element must still shift focus to that element.
#[test]
fn press_on_focusable_descendant_with_no_capture_still_shifts_focus() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let first = ctx.state(0, String::new);
                let second = ctx.state(1, String::new);
                Box::new(VStack::new((
                    TextField::new(first).frame_size(300.0, 40.0),
                    TextField::new(second).frame_size(300.0, 40.0),
                )))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.handle_input(mouse_press(150.0, 20.0));
    container.handle_input(mouse_release(150.0, 20.0));
    let first_focus = container
        .interaction_state()
        .focused()
        .expect("first field must be focused after click");

    container.handle_input(mouse_press(150.0, 60.0));
    container.handle_input(mouse_release(150.0, 60.0));
    let second_focus = container
        .interaction_state()
        .focused()
        .expect("second field must be focused after click");

    assert_ne!(
        first_focus, second_focus,
        "press on a focusable element with no capture-phase claim \
         must shift focus to it (regression check on the \
         focus-update reorder)",
    );
}

/// The host-owned session must survive a parent rebuild that runs while a
/// drag is in flight. It remains the sole positional owner even if async
/// search state rebuilds the popup before the next layout pass.
#[test]
fn scrollbar_drag_session_survives_parent_rebuild_before_layout() {
    let (handle, tx) = test_runtime_and_channel();
    let revision = Observable::new(0u32);
    let revision_for_view = revision.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                // Read the observable so this retained scope rebuilds when it
                // ticks — matching popup content that depends on async search
                // state which may change mid-drag.
                let _ = ctx.read(&revision_for_view);
                Box::new(
                    ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                        .scrollbar_visibility(ScrollbarVisibility::Always)
                        .frame_size(300.0, 200.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let thumb_x = 300.0 - 4.0;
    container.handle_input(mouse_press(thumb_x, 4.0));
    let session_id = container
        .interaction_state()
        .current_session()
        .expect("press at the thumb must establish a session")
        .id;
    assert!(container.interaction_state().captured().is_none());

    // Tick the observable and rebuild WITHOUT laying out yet — the
    // production path can run rebuild before the next layout pass when
    // events arrive faster than the frame loop. The session is host-owned,
    // so element-tree churn cannot replace it.
    revision.set(1);
    container.rebuild();

    container.handle_input(mouse_moved(thumb_x, 30.0));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(session_id),
        "session must survive a tree rebuild that runs between press \
         and the next move (parent observable ticked mid-drag)",
    );

    container.handle_input(mouse_release(thumb_x, 30.0));
    assert!(
        container.interaction_state().current_session().is_none(),
        "release after the rebuild must still end the session",
    );
}

/// Repeated rebuild/layout ticks must preserve the same SessionId and deliver
/// every move through the session handler, never through element capture.
#[test]
fn scrollbar_drag_session_id_survives_each_rebuild_layout_tick() {
    let (handle, tx) = test_runtime_and_channel();
    let revision = Observable::new(0u32);
    let revision_for_view = revision.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let _ = ctx.read(&revision_for_view);
                Box::new(
                    ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                        .scrollbar_visibility(ScrollbarVisibility::Always)
                        .frame_size(300.0, 200.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let thumb_x = 300.0 - 4.0;
    container.handle_input(mouse_press(thumb_x, 4.0));
    let session_id = container
        .interaction_state()
        .current_session()
        .expect("scrollbar press must establish a session")
        .id;
    assert!(container.interaction_state().captured().is_none());

    // Force a rebuild + layout cycle between every move. The session payload
    // and id must remain stable across all element-tree refreshes.
    for tick in 1..=4 {
        revision.set(tick);
        container.rebuild();
        container.layout();
        container.handle_input(mouse_moved(thumb_x, 4.0 + (tick as f32) * 10.0));
        assert_eq!(
            container
                .interaction_state()
                .current_session()
                .map(|session| session.id),
            Some(session_id),
            "session must persist across each rebuild+layout tick",
        );
        assert!(container.interaction_state().captured().is_none());
    }

    container.handle_input(mouse_release(thumb_x, 50.0));
    assert!(
        container.interaction_state().current_session().is_none(),
        "release after repeated rebuilds must end the session",
    );
}

/// End-to-end coverage for the exclusive host-owned scrollbar session. A press inside the
/// thumb installs a session; subsequent `MouseMoved` events bypass
/// three-phase dispatch and feed `SessionHandler::on_move`, which
/// mutates the scroll offset through the host's `HolderResolver`. The
/// session ends on the matching `MouseButton` release.
#[test]
fn scrollbar_drag_runs_through_pointer_session() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // Press at the thumb origin (scroll = 0) along the right edge.
    let thumb_x = 300.0 - 4.0;
    container.handle_input(mouse_press(thumb_x, 4.0));
    assert!(
        container.interaction_state().has_session(),
        "scrollbar press must install a PointerSession",
    );
    assert!(
        container.interaction_state().captured().is_none(),
        "exclusive scrollbar ownership must not acquire pointer capture",
    );
    container.layout();
    let spatial_rebuilds_before_move = container.spatial_index_bulk_rebuilds();
    assert!(
        container.layout_changed_since_last_index_rebuild,
        "drag-start layout should leave indexed geometry lazily stale",
    );

    // Drive a move via the public input pipeline; the session bypasses
    // three-phase dispatch and runs the handler. Track travel = 180px,
    // max scroll = 1800, so 30px of cursor travel = 300px of scroll.
    container.handle_input(mouse_moved(thumb_x, 4.0 + 30.0));
    assert_eq!(
        container.spatial_index_bulk_rebuilds(),
        spatial_rebuilds_before_move,
        "an exclusive session move must use current-tree hover and holder \
         routing without materializing stale R-trees",
    );
    // The same session manages the full gesture lifetime.
    assert!(container.interaction_state().has_session());

    // Release ends the session via the POINTER_UP condition.
    container.handle_input(mouse_release(thumb_x, 4.0 + 30.0));
    assert_eq!(
        container.spatial_index_bulk_rebuilds(),
        spatial_rebuilds_before_move,
        "the exclusive session's matching release must not materialize an \
         index it does not query",
    );
    assert!(
        !container.interaction_state().has_session(),
        "matching pointer release must end the session",
    );
    assert!(container.interaction_state().captured().is_none());
}

/// Session start must request an OS pointer grab so winit keeps
/// delivering motion past the window edge. End of session must release
/// the grab. The flags are surfaced through `InteractionState` and
/// drained by `FrameStep::apply_pointer_grab_if_changed` in production.
#[test]
fn scrollbar_drag_requests_os_pointer_grab() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let thumb_x = 300.0 - 4.0;
    assert!(!container.interaction_state().is_pointer_grab_active());

    container.handle_input(mouse_press(thumb_x, 4.0));
    assert!(
        container.interaction_state().is_pointer_grab_active(),
        "scrollbar press must request OS pointer grab",
    );
    assert!(
        container.interaction_state().pointer_grab_changed(),
        "grab transition must be visible to the window task drain",
    );
    container
        .interaction_state_mut()
        .acknowledge_pointer_grab_change();

    container.handle_input(mouse_release(thumb_x, 4.0));
    assert!(
        !container.interaction_state().is_pointer_grab_active(),
        "matching pointer release must release OS pointer grab",
    );
    assert!(
        container.interaction_state().pointer_grab_changed(),
        "grab release must be visible to the window task drain",
    );
}

/// `MouseLeft` events that race through the channel right after session
/// start would otherwise tear down hover + gesture state mid-drag. With
/// the cursor confined by the session grab they should not reach the
/// per-element pipeline, so the exclusive session stays intact.
#[test]
fn scrollbar_drag_suppresses_mouse_left_event() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    let thumb_x = 300.0 - 4.0;
    container.handle_input(mouse_press(thumb_x, 4.0));
    assert!(container.interaction_state().has_session());
    let session_id = container
        .interaction_state()
        .current_session()
        .expect("session")
        .id;
    assert!(container.interaction_state().captured().is_none());

    container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.interaction_state().has_session(),
        "MouseLeft during an active session must not tear down the session",
    );
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(session_id),
    );
    assert!(container.interaction_state().captured().is_none());
}

/// Hovering the scrollbar must surface the scrollbar's default cursor,
/// not the cursor of whatever interactive content sits underneath it.
/// Regression for the user-visible bug where hovering over a scrollbar
/// in a search dropdown displayed the row's `Pointer` cursor.
#[test]
fn scrollbar_hover_resolves_to_default_cursor_over_interactive_row() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                RectView::new()
                    .size(300.0, 2000.0)
                    .cursor(crate::input::CursorStyle::Pointer),
            )
            .scrollbar_visibility(ScrollbarVisibility::Always)
            .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // Hover the row body (far away from the scrollbar slot) →
    // cursor should reflect the row's Pointer.
    container.handle_input(mouse_moved(50.0, 100.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        crate::input::CursorStyle::Pointer,
        "row body should drive Pointer cursor",
    );

    // Hover the scrollbar slot (right edge) → cursor should be
    // the scrollbar's Default, not the row's Pointer.
    container.handle_input(mouse_moved(296.0, 100.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        crate::input::CursorStyle::Default,
        "scrollbar slot must surface its own cursor, not the row's",
    );
}

/// Pressing inside the scrollbar's hit-test area must route to the
/// scrollbar element and start a drag, even when the visible content
/// underneath is interactive.
#[test]
fn scrollbar_press_starts_drag_and_skips_underlying_row() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                RectView::new()
                    .size(300.0, 2000.0)
                    .cursor(crate::input::CursorStyle::Pointer),
            )
            .scrollbar_visibility(ScrollbarVisibility::Always)
            .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // Wake the bar by hovering it, then press near the thumb.
    container.handle_input(mouse_moved(296.0, 4.0));
    container.handle_input(mouse_press(294.0, 4.0));
    assert!(
        container.interaction_state().has_session(),
        "press in the scrollbar hot-zone must start a drag session",
    );
    container.handle_input(mouse_release(294.0, 4.0));
}

/// The hover/hit hot-zone matches the visible track width (no longer
/// inflated by an "active" thickness). A press 1 px to the left of the
/// default 8-px-wide vertical track must miss the scrollbar entirely —
/// the expansion-and-grab affordance only kicks in when the cursor is
/// actually over the painted strip, matching macOS overlay scrollbars.
#[test]
fn scrollbar_hot_zone_matches_visible_track_width() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // Press just OUTSIDE the rest hot-zone (default thickness is 8 px →
    // track spans x=292..300; x=291 is 1 px to the left). No drag
    // session should start — the cursor is over content, not the bar.
    container.handle_input(mouse_press(291.0, 4.0));
    assert!(
        container.interaction_state().current_session().is_none(),
        "press at x=291 (1 px left of the default 8-px hot-zone) must NOT start a scrollbar drag",
    );
    container.handle_input(mouse_release(291.0, 4.0));

    // Press just INSIDE the hot-zone — drag starts.
    container.handle_input(mouse_press(293.0, 4.0));
    assert!(
        container.interaction_state().current_session().is_some(),
        "press at x=293 (inside the default 8-px hot-zone) must start a scrollbar drag",
    );
    assert!(container.interaction_state().captured().is_none());
    container.handle_input(mouse_release(293.0, 4.0));
}

/// A themable scrollbar thickness must flow into the hit-test hot-zone
/// the same way it flows into the painted strip. With `thickness=16.0`,
/// the track spans x=284..300; a press at x=283 (1 px outside) must
/// miss, and one at x=290 (well inside the wider zone — but outside the
/// default 8-px zone) must start the drag.
#[test]
fn scrollbar_hot_zone_picks_up_themed_thickness() {
    use crate::composites::ScrollbarStyle;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
                .scrollbar_visibility(ScrollbarVisibility::Always)
                .scrollbar_style(ScrollbarStyle {
                    thickness: 16.0,
                    ..ScrollbarStyle::default()
                })
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(300.0, 200.0));
    container.rebuild();
    container.layout();

    // 1 px left of the 16-px hot-zone (track x=284..300).
    container.handle_input(mouse_press(283.0, 4.0));
    assert!(
        container.interaction_state().current_session().is_none(),
        "press at x=283 (just left of the 16-px hot-zone) must NOT start a scrollbar drag",
    );
    container.handle_input(mouse_release(283.0, 4.0));

    // Well inside the 16-px hot-zone but outside the default 8-px one —
    // proves the resolved thickness, not a fixed default, drives the
    // hit-test.
    container.handle_input(mouse_press(290.0, 4.0));
    assert!(
        container.interaction_state().current_session().is_some(),
        "press at x=290 (inside the 16-px hot-zone) must start a scrollbar drag",
    );
    assert!(container.interaction_state().captured().is_none());
    container.handle_input(mouse_release(290.0, 4.0));
}
