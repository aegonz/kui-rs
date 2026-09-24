use super::*;
use crate::component::{
    AnyElement, BuildContext, Element, EventContext, EventHandler, EventOutcome, LayoutCtx,
    PointerGestureEvent,
};
use crate::composites::{
    AxisExtents, GridCell, GridViewportState, LazyVStack, LazyVStackElement, ScrollOffset,
    ScrollPhysics, ScrollView, ScrollViewElement, ScrollWheelBehavior, ScrollbarVisibility,
    TableIndex, VirtualGrid, VirtualGridElement,
};
use crate::event::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind,
};
use crate::input::ScrollDelta;
use crate::render::RenderContext;

fn uniform_extents(count: u64, extent: f64) -> AxisExtents {
    AxisExtents::uniform(TableIndex::new(count), extent).unwrap()
}

#[derive(Clone)]
struct PassivePressProbe {
    presses: Arc<AtomicUsize>,
    size: Size,
}

struct PassivePressProbeElement {
    id: ElementId,
    presses: Arc<AtomicUsize>,
    size: Size,
}

#[derive(Clone)]
struct OpaqueSignalProbe {
    deliveries: Arc<AtomicUsize>,
    size: Size,
}

struct OpaqueSignalProbeElement {
    id: ElementId,
    deliveries: Arc<AtomicUsize>,
    size: Size,
}

#[derive(Clone)]
struct MovingContentProbe {
    id: ElementId,
    signal_bounds: Arc<std::sync::Mutex<Vec<Rect>>>,
    press_bounds: Arc<std::sync::Mutex<Vec<Rect>>>,
    size: Size,
}

struct MovingContentProbeElement {
    id: ElementId,
    signal_bounds: Arc<std::sync::Mutex<Vec<Rect>>>,
    press_bounds: Arc<std::sync::Mutex<Vec<Rect>>>,
    size: Size,
}

impl View for MovingContentProbe {
    type Element = MovingContentProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        MovingContentProbeElement {
            id: self.id,
            signal_bounds: Arc::clone(&self.signal_bounds),
            press_bounds: Arc::clone(&self.press_bounds),
            size: self.size,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.signal_bounds = Arc::clone(&self.signal_bounds);
        element.press_bounds = Arc::clone(&self.press_bounds);
        element.size = self.size;
        false
    }
}

impl Element for MovingContentProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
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

impl EventHandler for MovingContentProbeElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, bounds: Rect) -> EventOutcome {
        self.signal_bounds.lock().unwrap().push(bounds);
        // Bubble so the ScrollView applies the actual offset mutation.
        EventOutcome::ignored()
    }

    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if matches!(event, InputEvent::MouseButton { pressed: true, .. }) {
            self.press_bounds.lock().unwrap().push(bounds);
            EventOutcome::handled()
        } else {
            EventOutcome::ignored()
        }
    }
}

impl View for OpaqueSignalProbe {
    type Element = OpaqueSignalProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        OpaqueSignalProbeElement {
            id: ElementId::new(),
            deliveries: Arc::clone(&self.deliveries),
            size: self.size,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.deliveries = Arc::clone(&self.deliveries);
        element.size = self.size;
        false
    }
}

impl Element for OpaqueSignalProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn occludes_pointer_signals(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for OpaqueSignalProbeElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        self.deliveries.fetch_add(1, Ordering::SeqCst);
        EventOutcome::handled()
    }
}

impl View for PassivePressProbe {
    type Element = PassivePressProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PassivePressProbeElement {
            id: ElementId::new(),
            presses: Arc::clone(&self.presses),
            size: self.size,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.presses = Arc::clone(&self.presses);
        element.size = self.size;
        false
    }
}

impl Element for PassivePressProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for PassivePressProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if matches!(event, InputEvent::MouseButton { pressed: true, .. }) {
            self.presses.fetch_add(1, Ordering::SeqCst);
            EventOutcome::handled()
        } else {
            EventOutcome::ignored()
        }
    }
}

fn mounted_container(view_factory: ViewFactory, size: Size) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(size);
    container.rebuild();
    container.layout();
    container
}

fn scroll_pixels(x: f64, y: f64, px: f32, py: f32) -> PointerSignalEvent {
    PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x, y },
        x: px,
        y: py,
        timestamp: EventTimestamp::now(),
    }
}

fn dispatch_signal(container: &mut ViewContainer, event: PointerSignalEvent) -> bool {
    container.handle_pointer_signal_input(event).is_handled()
}

fn dispatch_gesture(container: &mut ViewContainer, event: PointerGestureEvent) -> bool {
    container.handle_pointer_gesture_input(event).is_handled()
}

fn dispatch_wheel_sequence(container: &mut ViewContainer, event: WheelSequenceEvent) -> bool {
    container.handle_wheel_sequence_input(event).is_handled()
}

fn wheel_direct(id: u64, event: PointerGestureEvent) -> WheelSequenceEvent {
    WheelSequenceEvent {
        id: WheelSequenceId(id),
        kind: WheelSequenceKind::Direct(event),
    }
}

fn wheel_tail(
    id: u64,
    phase: PointerMomentumPhase,
    delta_y: f64,
    x: f32,
    y: f32,
    timestamp: EventTimestamp,
) -> WheelSequenceEvent {
    WheelSequenceEvent {
        id: WheelSequenceId(id),
        kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
            signal: PointerSignalEvent::Scroll {
                delta: ScrollDelta::Pixels { x: 0.0, y: delta_y },
                x,
                y,
                timestamp,
            },
            phase,
        }),
    }
}

fn timestamp_after(base: EventTimestamp, millis: u64) -> EventTimestamp {
    EventTimestamp {
        instant: base.instant + Duration::from_millis(millis),
        tick: base.tick + millis,
    }
}

fn collect_scroll_offsets(container: &ViewContainer) -> Vec<ScrollOffset> {
    let mut offsets = Vec::new();
    if let Some(root) = container.reconciler.root() {
        collect_scroll_offsets_from(root, &mut offsets);
    }
    offsets
}

fn collect_scroll_offsets_from(node: &dyn AnyElement, offsets: &mut Vec<ScrollOffset>) {
    if let Some(scroll_view) = node.as_any().downcast_ref::<ScrollViewElement>() {
        offsets.push(scroll_view.scroll_offset());
    }

    for child in node.children() {
        collect_scroll_offsets_from(child.as_ref(), offsets);
    }
}

fn find_first_scroll_view_mut(node: &mut dyn AnyElement) -> Option<&mut ScrollViewElement> {
    if node.as_any().is::<ScrollViewElement>() {
        return node.as_any_mut().downcast_mut::<ScrollViewElement>();
    }
    node.children_mut()
        .iter_mut()
        .find_map(|child| find_first_scroll_view_mut(child.as_mut()))
}

fn find_virtual_grid_viewport(container: &ViewContainer) -> Option<GridViewportState> {
    fn find(node: &dyn AnyElement) -> Option<GridViewportState> {
        if let Some(grid) = node.as_any().downcast_ref::<VirtualGridElement>() {
            return Some(grid.viewport_state());
        }
        node.children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }

    container.reconciler.root().and_then(find)
}

fn find_lazy_button_list_offset(container: &ViewContainer) -> Option<f32> {
    type LazyButtonListElement = LazyVStackElement<usize, Button<TextView>, ButtonRowFactory>;

    fn find(node: &dyn AnyElement) -> Option<f32> {
        if let Some(list) = node.as_any().downcast_ref::<LazyButtonListElement>() {
            return Some(list.scroll_offset());
        }

        for child in node.children() {
            if let Some(offset) = find(child.as_ref()) {
                return Some(offset);
            }
        }

        None
    }

    container.reconciler.root().and_then(find)
}

type ButtonRowFactory = fn(&usize) -> Button<TextView>;

fn button_row(index: &usize) -> Button<TextView> {
    Button::text(format!("Row {index}")).fixed_size(180.0, 28.0)
}

#[test]
fn scroll_view_does_not_manually_forward_body_click() {
    let passive_presses = Arc::new(AtomicUsize::new(0));
    let passive_for_factory = Arc::clone(&passive_presses);
    let passive_factory: ViewFactory = Box::new(move || {
        Box::new(
            ScrollView::vertical(PassivePressProbe {
                presses: Arc::clone(&passive_for_factory),
                size: Size::new(240.0, 800.0),
            })
            .scrollbar_visibility(ScrollbarVisibility::Hidden),
        )
    });
    let mut passive = mounted_container(passive_factory, Size::new(240.0, 120.0));

    click_left(&mut passive, 20.0, 20.0);
    assert_eq!(
        passive_presses.load(Ordering::SeqCst),
        0,
        "a passive immediate child must not become a click target through ScrollView containment",
    );

    let button_clicks = Arc::new(AtomicUsize::new(0));
    let clicks_for_factory = Arc::clone(&button_clicks);
    let button_factory: ViewFactory = Box::new(move || {
        let clicks = Arc::clone(&clicks_for_factory);
        Box::new(
            ScrollView::vertical(VStack::new((
                Button::text("Hit target")
                    .on_click(move || {
                        clicks.fetch_add(1, Ordering::SeqCst);
                    })
                    .fill_width(),
                RectView::new().size(240.0, 800.0),
            )))
            .scrollbar_visibility(ScrollbarVisibility::Hidden),
        )
    });
    let mut interactive = mounted_container(button_factory, Size::new(240.0, 120.0));

    click_left(&mut interactive, 20.0, 12.0);
    assert_eq!(
        button_clicks.load(Ordering::SeqCst),
        1,
        "the host-routed Button descendant must activate exactly once",
    );
}

#[test]
fn lazy_vstack_routes_only_hit_tested_row_descendant() {
    let passive_presses = Arc::new(AtomicUsize::new(0));
    let passive_for_factory = Arc::clone(&passive_presses);
    let passive_factory: ViewFactory = Box::new(move || {
        let presses = Arc::clone(&passive_for_factory);
        Box::new(LazyVStack::new(
            (0..100).collect::<Vec<_>>(),
            32.0,
            move |_| PassivePressProbe {
                presses: Arc::clone(&presses),
                size: Size::new(200.0, 32.0),
            },
        ))
    });
    let mut passive = mounted_container(passive_factory, Size::new(200.0, 96.0));

    click_left(&mut passive, 20.0, 16.0);
    assert_eq!(
        passive_presses.load(Ordering::SeqCst),
        0,
        "a passive realized row must not become a click target through LazyVStack containment",
    );

    let button_clicks = Arc::new(AtomicUsize::new(0));
    let clicks_for_factory = Arc::clone(&button_clicks);
    let button_factory: ViewFactory = Box::new(move || {
        let clicks = Arc::clone(&clicks_for_factory);
        Box::new(LazyVStack::new(
            (0..100).collect::<Vec<_>>(),
            32.0,
            move |index| {
                let clicks = Arc::clone(&clicks);
                Button::text(format!("Row {index}"))
                    .on_click(move || {
                        clicks.fetch_add(1, Ordering::SeqCst);
                    })
                    .fill_width()
            },
        ))
    });
    let mut interactive = mounted_container(button_factory, Size::new(200.0, 96.0));

    click_left(&mut interactive, 20.0, 16.0);
    assert_eq!(
        button_clicks.load(Ordering::SeqCst),
        1,
        "the host-routed Button row must activate exactly once",
    );
}

#[test]
fn scroll_signal_scrolls_horizontal_scroll_view_over_interactive_child() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::horizontal(
                HStack::new((
                    Button::text("One").fixed_size(120.0, 28.0),
                    Button::text("Two").fixed_size(120.0, 28.0),
                    Button::text("Three").fixed_size(120.0, 28.0),
                ))
                .spacing(0.0),
            )
            .frame_size(120.0, 32.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 32.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(-80.0, 0.0, 20.0, 16.0)
    ));

    let offsets = collect_scroll_offsets(&container);
    assert_eq!(offsets.len(), 1);
    assert_eq!(offsets[0].x, 80.0);
}

#[test]
fn scroll_defers_spatial_index_refresh_until_the_next_geometry_query() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    Button::text("Top").fixed_size(120.0, 100.0),
                    Button::text("Bottom").fixed_size(120.0, 100.0),
                ))
                .spacing(0.0),
            )
            .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));
    let before_scroll = container.spatial_index_rebuild_invocations();

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -100.0, 60.0, 50.0),
    ));
    assert_eq!(
        container.spatial_index_rebuild_invocations(),
        before_scroll,
        "scroll should mark geometry stale without synchronously walking the tree",
    );

    container.handle_input(InputEvent::MouseMoved {
        x: 60.0,
        y: 50.0,
        timestamp: EventTimestamp::now(),
    });
    assert_eq!(
        container.spatial_index_rebuild_invocations(),
        before_scroll + 1,
        "the next geometry-dependent event must refresh the stale index exactly once",
    );
}

#[test]
fn phase_less_wheel_uses_fresh_geometry_without_rebuilding_spatial_indices() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    ScrollView::vertical(RectView::new().size(120.0, 200.0))
                        .frame_size(120.0, 100.0),
                    ScrollView::vertical(RectView::new().size(120.0, 200.0))
                        .frame_size(120.0, 100.0),
                ))
                .spacing(0.0),
            )
            .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));
    let before = container.spatial_index_rebuild_invocations();

    // Fill inner A, then bubble at A's edge to move the outer viewport so
    // inner B is under the stationary pointer.
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 60.0, 50.0),
    ));
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 60.0, 50.0),
    ));

    // A phase-less tick is a new targeting observation. It must hit B from
    // live bounds without rebuilding the active/passive R-trees and id maps.
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -40.0, 60.0, 50.0),
    ));
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![
            ScrollOffset::new(0.0, 100.0),
            ScrollOffset::new(0.0, 100.0),
            ScrollOffset::new(0.0, 40.0),
        ],
    );
    assert_eq!(
        container.spatial_index_rebuild_invocations(),
        before,
        "fresh stale-index wheel queries must not rebuild both spatial indices",
    );
}

#[test]
fn translated_query_keeps_the_stationary_scroll_view_viewport_hittable() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().size(120.0, 400.0))
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));
    let before = container.spatial_index_rebuild_invocations();

    // RectView is intentionally not a pointer-signal participant. After the
    // first offset-only mutation, the stationary viewport itself must remain
    // in the unchanged spatial group so the next signal can still target it.
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -20.0, 60.0, 50.0),
    ));
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -20.0, 60.0, 50.0),
    ));
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![ScrollOffset::new(0.0, 40.0)],
    );
    assert_eq!(container.spatial_index_rebuild_invocations(), before);
}

#[test]
fn direct_interactive_content_root_inherits_the_viewport_translation() {
    let content_id = ElementId::new();
    let signal_bounds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let press_bounds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let signal_bounds_for_view = Arc::clone(&signal_bounds);
    let press_bounds_for_view = Arc::clone(&press_bounds);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            ScrollView::vertical(MovingContentProbe {
                id: content_id,
                signal_bounds: Arc::clone(&signal_bounds_for_view),
                press_bounds: Arc::clone(&press_bounds_for_view),
                size: Size::new(120.0, 300.0),
            })
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -40.0, 60.0, 50.0),
    ));
    let viewport_id = {
        let root = container.reconciler.root_mut().expect("mounted root");
        Element::element_id(find_first_scroll_view_mut(root).expect("mounted ScrollView"))
    };
    assert_ne!(viewport_id, content_id);
    assert_eq!(
        container.sole_translated_subtree_root_id(),
        Some(content_id),
        "translation attribution must name the actual moving content root",
    );

    assert!(
        !container.register_translated_subtree(crate::component::TranslatedSubtree {
            root_id: viewport_id,
            delta: Point::new(0.0, -1.0),
        }),
        "a stationary viewport is not a declared raw translation root",
    );

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -40.0, 60.0, 50.0),
    ));
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 60.0,
        y: 50.0,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    let seen_signal_bounds = signal_bounds.lock().unwrap();
    assert_eq!(seen_signal_bounds.len(), 2);
    assert_eq!(seen_signal_bounds[0].top(), 0.0);
    assert_eq!(seen_signal_bounds[1].top(), -40.0);
    assert_eq!(press_bounds.lock().unwrap()[0].top(), -80.0);
    assert_eq!(collect_scroll_offsets(&container)[0].y, 80.0);
}

#[derive(Debug)]
struct ScrollSpatialIds {
    viewport: ElementId,
    content: ElementId,
    scrollbars: Vec<ElementId>,
}

fn collect_scroll_spatial_ids(node: &dyn AnyElement, out: &mut Vec<ScrollSpatialIds>) {
    if let Some(scroll) = node.as_any().downcast_ref::<ScrollViewElement>() {
        let children = Element::children(scroll);
        out.push(ScrollSpatialIds {
            viewport: Element::element_id(scroll),
            content: children[0].element_id(),
            scrollbars: children[1..]
                .iter()
                .map(|child| child.element_id())
                .collect(),
        });
    }
    for child in node.children() {
        collect_scroll_spatial_ids(child.as_ref(), out);
    }
}

#[test]
fn nested_content_translations_leave_each_viewport_and_scrollbar_in_its_parent_group() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    ScrollView::vertical(RectView::new().size(120.0, 300.0))
                        .scrollbar_visibility(ScrollbarVisibility::Always)
                        .frame_size(120.0, 100.0),
                    RectView::new().size(120.0, 100.0),
                ))
                .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Always)
            .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));
    let mut ids = Vec::new();
    collect_scroll_spatial_ids(container.reconciler.root().expect("mounted root"), &mut ids);
    assert_eq!(ids.len(), 2);
    let outer = &ids[0];
    let nested = &ids[1];
    assert!(!outer.scrollbars.is_empty());
    assert!(!nested.scrollbars.is_empty());

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 50.0, 50.0),
    ));
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 50.0, 50.0),
    ));
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![ScrollOffset::new(0.0, 100.0), ScrollOffset::new(0.0, 200.0),],
    );

    assert_eq!(container.pending_translation_for_id(outer.viewport), None);
    for &scrollbar in &outer.scrollbars {
        assert_eq!(container.pending_translation_for_id(scrollbar), None);
    }
    assert_eq!(
        container.pending_translation_for_id(outer.content),
        Some(Point::new(0.0, -100.0)),
    );
    assert_eq!(
        container.pending_translation_for_id(nested.viewport),
        Some(Point::new(0.0, -100.0)),
    );
    for &scrollbar in &nested.scrollbars {
        assert_eq!(
            container.pending_translation_for_id(scrollbar),
            Some(Point::new(0.0, -100.0)),
        );
    }
    assert_eq!(
        container.pending_translation_for_id(nested.content),
        Some(Point::new(0.0, -300.0)),
    );
}

#[test]
fn translated_raw_query_finds_fully_clipped_opaque_target_after_scroll() {
    let deliveries = Arc::new(AtomicUsize::new(0));
    let deliveries_for_view = Arc::clone(&deliveries);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    RectView::new().size(120.0, 60.0),
                    OpaqueSignalProbe {
                        deliveries: Arc::clone(&deliveries_for_view),
                        size: Size::new(120.0, 60.0),
                    },
                ))
                .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(120.0, 60.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 60.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -60.0, 40.0, 30.0),
    ));
    assert_eq!(deliveries.load(Ordering::SeqCst), 0);
    assert_eq!(collect_scroll_offsets(&container)[0].y, 60.0);

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -10.0, 40.0, 30.0),
    ));
    assert_eq!(
        deliveries.load(Ordering::SeqCst),
        1,
        "the translated raw index must discover and route to the live opaque target",
    );
    assert_eq!(
        collect_scroll_offsets(&container)[0].y,
        60.0,
        "the opaque target must consume the sample before it reaches the ScrollView",
    );
}

#[test]
fn unattributed_geometry_change_uses_sound_live_tree_fallback() {
    let deliveries = Arc::new(AtomicUsize::new(0));
    let deliveries_for_view = Arc::clone(&deliveries);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    RectView::new().size(120.0, 60.0),
                    OpaqueSignalProbe {
                        deliveries: Arc::clone(&deliveries_for_view),
                        size: Size::new(120.0, 60.0),
                    },
                ))
                .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(120.0, 60.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 60.0));

    let root = container.reconciler.root_mut().expect("mounted root");
    find_first_scroll_view_mut(root)
        .expect("ScrollView element")
        .set_scroll_offset(ScrollOffset::new(0.0, 60.0));
    container.mark_spatial_geometry_unknown();

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -10.0, 40.0, 30.0),
    ));
    assert_eq!(
        deliveries.load(Ordering::SeqCst),
        1,
        "unknown geometry must tree-query current bounds instead of trusting stale spatial entries",
    );
    assert_eq!(collect_scroll_offsets(&container)[0].y, 60.0);
}

#[test]
fn pending_virtual_grid_layout_uses_live_cell_bounds_for_next_wheel_tick() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VirtualGrid::new(
            uniform_extents(2, 50.0),
            uniform_extents(1, 120.0),
            |cell| {
                Some(GridCell::coordinate(
                    cell,
                    Box::new(
                        ScrollView::vertical(RectView::new().size(120.0, 100.0))
                            .scrollbar_visibility(ScrollbarVisibility::Hidden)
                            .frame_size(120.0, 50.0),
                    ) as Box<dyn AnyView>,
                ))
            },
        ))
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 50.0));

    // Fill the nested scroller in row A, then refresh the index so the next
    // stale condition comes only from VirtualGrid's targeted LAYOUT outcome.
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 60.0, 25.0),
    ));
    container.rebuild_spatial_index();
    assert!(!container.layout_changed_since_last_index_rebuild);

    // A is at its edge, so this tick bubbles into VirtualGrid. The grid moves
    // row B under the pointer synchronously and leaves its relayout pending.
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 60.0, 25.0),
    ));
    assert!(container.needs_layout());
    assert_eq!(
        find_virtual_grid_viewport(&container)
            .unwrap()
            .position
            .rows
            .leading(),
        TableIndex::new(1),
    );

    // The next tick must see B from live cell bounds. Querying the still-clean
    // old R-tree would incorrectly route back to A.
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -20.0, 60.0, 25.0),
    ));
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![ScrollOffset::new(0.0, 50.0), ScrollOffset::new(0.0, 20.0),],
    );
}

#[test]
fn pending_virtual_grid_layout_refreshes_positional_click_target() {
    let clicks = std::sync::Arc::new([
        std::sync::atomic::AtomicUsize::new(0),
        std::sync::atomic::AtomicUsize::new(0),
    ]);
    let clicks_for_view = std::sync::Arc::clone(&clicks);
    let view_factory: ViewFactory = Box::new(move || {
        let clicks = std::sync::Arc::clone(&clicks_for_view);
        Box::new(VirtualGrid::new(
            uniform_extents(2, 50.0),
            uniform_extents(1, 120.0),
            move |cell| {
                let clicks = std::sync::Arc::clone(&clicks);
                let row = usize::try_from(cell.row.get()).expect("test row fits usize");
                Some(GridCell::coordinate(
                    cell,
                    Box::new(
                        Button::text(format!("row {row}"))
                            .on_click(move || {
                                clicks[row].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            })
                            .fixed_size(120.0, 50.0),
                    ) as Box<dyn AnyView>,
                ))
            },
        ))
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 50.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 60.0, 25.0),
    ));
    assert!(container.needs_layout());
    assert_eq!(
        find_virtual_grid_viewport(&container)
            .unwrap()
            .position
            .rows
            .leading(),
        TableIndex::new(1),
    );

    let modifiers = Modifiers::default();
    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        modifiers,
        x: 60.0,
        y: 25.0,
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        modifiers,
        x: 60.0,
        y: 25.0,
        timestamp: EventTimestamp::now(),
    }));

    assert_eq!(clicks[0].load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        clicks[1].load(std::sync::atomic::Ordering::SeqCst),
        1,
        "same-frame click must use row B's live bounds, not the stale R-tree entry for row A",
    );
}

fn vertical_button_scroller() -> Box<dyn AnyView> {
    Box::new(
        ScrollView::vertical(
            VStack::new((
                Button::text("One").fixed_size(120.0, 80.0),
                Button::text("Two").fixed_size(120.0, 80.0),
                Button::text("Three").fixed_size(120.0, 80.0),
                Button::text("Four").fixed_size(120.0, 80.0),
            ))
            .spacing(0.0),
        )
        .scrollbar_visibility(ScrollbarVisibility::Hidden)
        .frame_size(120.0, 80.0),
    )
}

#[test]
fn tab_focus_scrolls_a_clipped_descendant_into_view() {
    let view_factory: ViewFactory = Box::new(|| vertical_button_scroller());
    let mut container = mounted_container(view_factory, Size::new(120.0, 80.0));
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    for _ in 0..3 {
        assert!(container.handle_input(keyboard_key_event(
            Key::Named(NamedKey::Tab),
            PhysicalKey::Code(PhysicalKeyCode::Tab),
            Modifiers::empty(),
        )));
    }

    assert!(
        collect_scroll_offsets(&container)[0].y >= 160.0,
        "keyboard focus must reveal the third button",
    );
}

#[test]
fn unhandled_page_down_scrolls_the_nearest_focused_scroll_ancestor() {
    let view_factory: ViewFactory = Box::new(|| vertical_button_scroller());
    let mut container = mounted_container(view_factory, Size::new(120.0, 80.0));
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Code(PhysicalKeyCode::Tab),
        Modifiers::empty(),
    )));

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::PageDown),
        PhysicalKey::Code(PhysicalKeyCode::PageDown),
        Modifiers::empty(),
    )));
    assert_eq!(collect_scroll_offsets(&container)[0].y, 80.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::ArrowDown),
        PhysicalKey::Code(PhysicalKeyCode::ArrowDown),
        Modifiers::empty(),
    )));
    assert_eq!(collect_scroll_offsets(&container)[0].y, 120.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::End),
        PhysicalKey::Code(PhysicalKeyCode::End),
        Modifiers::empty(),
    )));
    assert_eq!(collect_scroll_offsets(&container)[0].y, 240.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::PageUp),
        PhysicalKey::Code(PhysicalKeyCode::PageUp),
        Modifiers::empty(),
    )));
    assert_eq!(collect_scroll_offsets(&container)[0].y, 160.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Home),
        PhysicalKey::Code(PhysicalKeyCode::Home),
        Modifiers::empty(),
    )));
    assert_eq!(collect_scroll_offsets(&container)[0].y, 0.0);
}

#[test]
fn focused_control_can_consume_arrow_key_before_scroll_default() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::horizontal(
                HStack::new((
                    Reactive::scope(|ctx: &mut ReactiveContext<'_>| {
                        TextField::new(ctx.state(0, || "caret".to_string())).frame_size(180.0, 34.0)
                    }),
                    RectView::new().size(180.0, 34.0),
                ))
                .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(120.0, 34.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 34.0));
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Code(PhysicalKeyCode::Tab),
        Modifiers::empty(),
    )));

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::ArrowRight),
        PhysicalKey::Code(PhysicalKeyCode::ArrowRight),
        Modifiers::empty(),
    )));
    assert_eq!(
        collect_scroll_offsets(&container)[0].x,
        0.0,
        "a focused text control's handled caret key must suppress scrolling",
    );
}

#[test]
fn horizontal_scroll_offset_survives_hover_leave_rebuild() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::horizontal(
                HStack::new((
                    Button::text("One").fixed_size(120.0, 28.0),
                    Button::text("Two").fixed_size(120.0, 28.0),
                    Button::text("Three").fixed_size(120.0, 28.0),
                ))
                .spacing(0.0),
            )
            .frame_size(120.0, 32.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 32.0));

    container.handle_input(InputEvent::MouseMoved {
        x: 20.0,
        y: 16.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(-80.0, 0.0, 20.0, 16.0)
    ));
    assert_eq!(collect_scroll_offsets(&container)[0].x, 80.0);

    container.handle_input(InputEvent::MouseMoved {
        x: 180.0,
        y: 16.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    }));
    container.rebuild();
    container.layout();

    assert_eq!(collect_scroll_offsets(&container)[0].x, 80.0);
}

#[test]
fn scroll_signal_over_passive_content_reaches_scroll_container() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(ScrollView::horizontal(RectView::new().size(360.0, 30.0)).frame_size(120.0, 30.0))
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 30.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(-60.0, 0.0, 20.0, 15.0)
    ));

    let offsets = collect_scroll_offsets(&container);
    assert_eq!(offsets.len(), 1);
    assert_eq!(offsets[0].x, 60.0);
}

#[test]
fn nested_scroll_signals_chain_from_inner_boundary_to_ancestor() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    ScrollView::vertical(RectView::new().size(120.0, 300.0))
                        .frame_size(120.0, 80.0),
                    RectView::new().size(120.0, 300.0),
                ))
                .spacing(0.0),
            )
            .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1000.0, 40.0, 40.0)
    ));
    let offsets = collect_scroll_offsets(&container);
    assert_eq!(offsets.len(), 2);
    assert_eq!(offsets[0].y, 0.0);
    assert_eq!(offsets[1].y, 220.0);

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1000.0, 40.0, 40.0)
    ));
    let offsets = collect_scroll_offsets(&container);
    assert!(offsets[0].y > 0.0);
    assert_eq!(offsets[1].y, 220.0);
}

#[test]
fn nested_subthreshold_scroll_is_banked_only_by_the_surface_that_can_consume_it() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    ScrollView::vertical(RectView::new().size(120.0, 300.0))
                        .frame_size(120.0, 80.0),
                    RectView::new().size(120.0, 300.0),
                ))
                .spacing(0.0),
            )
            .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));

    // While the inner surface can scroll, it owns even the retained (<0.5px)
    // samples. They must not also accumulate in the outer surface.
    for _ in 0..3 {
        assert!(dispatch_signal(
            &mut container,
            scroll_pixels(0.0, -0.2, 40.0, 40.0),
        ));
    }
    let offsets = collect_scroll_offsets(&container);
    assert_eq!(offsets[0].y, 0.0);
    assert!(
        (offsets[1].y - 0.6).abs() < 0.01,
        "three retained samples should release once into the inner surface: {offsets:?}",
    );

    // Move the inner surface to its edge. A fresh sub-threshold sample now
    // belongs to the outer surface, but one sample alone must not release. If
    // the outer bank saw the earlier inner-owned samples, it jumps by 0.6 here.
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -1_000.0, 40.0, 40.0),
    ));
    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -0.2, 40.0, 40.0),
    ));
    let offsets = collect_scroll_offsets(&container);
    assert_eq!(offsets[1].y, 220.0);
    assert_eq!(
        offsets[0].y, 0.0,
        "the ancestor bank must start clean when edge chaining begins",
    );
}

#[test]
fn virtual_grid_scroll_uses_incremental_relayout_instead_of_full_tree_clear() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VirtualGrid::new(
            uniform_extents(1_000, 20.0),
            uniform_extents(10, 50.0),
            |_cell| None,
        ))
    });
    let mut container = mounted_container(view_factory, Size::new(300.0, 200.0));
    let full_before = container.full_relayout_passes();
    assert_eq!(
        container.translated_spatial_entry_counts(),
        (0, 0),
        "layout-driven VirtualGrid must not populate ScrollView-only raw indices",
    );

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -20.0, 100.0, 100.0),
    ));
    assert!(container.needs_layout());
    container.layout();

    assert_eq!(container.translated_spatial_entry_counts(), (0, 0));

    assert_eq!(
        container.full_relayout_passes(),
        full_before,
        "an offset-only grid scroll must mark its relayout boundary instead of clearing the whole layout cache",
    );
}

#[test]
fn unhandled_scroll_keys_move_the_focused_virtual_grid() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VirtualGrid::new(
            uniform_extents(1_000, 20.0),
            uniform_extents(20, 50.0),
            |cell| {
                Some(GridCell::coordinate(
                    cell,
                    Box::new(Button::text("cell").fixed_size(50.0, 20.0)) as Box<dyn AnyView>,
                ))
            },
        ))
    });
    let mut container = mounted_container(view_factory, Size::new(300.0, 200.0));
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Code(PhysicalKeyCode::Tab),
        Modifiers::empty(),
    )));

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::PageDown),
        PhysicalKey::Code(PhysicalKeyCode::PageDown),
        Modifiers::empty(),
    )));
    let viewport = find_virtual_grid_viewport(&container).unwrap();
    assert_eq!(viewport.position.rows.leading(), TableIndex::new(10));
    assert_eq!(viewport.position.rows.intra_cell(), 0.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::ArrowRight),
        PhysicalKey::Code(PhysicalKeyCode::ArrowRight),
        Modifiers::empty(),
    )));
    let viewport = find_virtual_grid_viewport(&container).unwrap();
    assert_eq!(viewport.position.columns.leading(), TableIndex::ZERO);
    assert_eq!(viewport.position.columns.intra_cell(), 40.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::End),
        PhysicalKey::Code(PhysicalKeyCode::End),
        Modifiers::empty(),
    )));
    let viewport = find_virtual_grid_viewport(&container).unwrap();
    assert_eq!(viewport.position.rows.leading(), TableIndex::new(990));
    assert_eq!(viewport.position.rows.intra_cell(), 0.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Home),
        PhysicalKey::Code(PhysicalKeyCode::Home),
        Modifiers::empty(),
    )));
    let viewport = find_virtual_grid_viewport(&container).unwrap();
    assert_eq!(viewport.position.rows.leading(), TableIndex::ZERO);
    assert_eq!(viewport.position.rows.intra_cell(), 0.0);
}

#[test]
fn scroll_keys_use_the_hovered_grid_when_nothing_is_focusable() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VirtualGrid::new(
            uniform_extents(1_000, 20.0),
            uniform_extents(2, 50.0),
            |_cell| None,
        ))
    });
    let mut container = mounted_container(view_factory, Size::new(100.0, 200.0));
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseMoved {
        x: 50.0,
        y: 100.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(container.cached_focus_path.is_none());
    assert_eq!(
        container.interaction_state.cursor_position(),
        Some(Point::new(50.0, 100.0)),
    );
    container.rebuild_spatial_index();
    assert!(
        container
            .hit_test_pointer_signal_target(Point::new(50.0, 100.0))
            .is_some(),
        "the empty grid must remain a positional scroll target",
    );

    assert!(container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::PageDown),
        PhysicalKey::Code(PhysicalKeyCode::PageDown),
        Modifiers::empty(),
    )));
    let viewport = find_virtual_grid_viewport(&container).unwrap();
    assert_eq!(viewport.position.rows.leading(), TableIndex::new(10));
    assert_eq!(viewport.position.rows.intra_cell(), 0.0);
}

#[test]
fn lazy_vstack_scroll_uses_incremental_relayout_instead_of_full_tree_clear() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            LazyVStack::new((0..1_000).collect::<Vec<_>>(), 20.0, |_item| Empty)
                .frame_size(300.0, 200.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(300.0, 200.0));
    let full_before = container.full_relayout_passes();

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -20.0, 100.0, 100.0),
    ));
    assert!(container.needs_layout());
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before,
        "an offset-only lazy-list scroll must mark its relayout boundary instead of clearing the whole layout cache",
    );
}

#[test]
fn horizontal_scroll_signal_ignores_vertical_wheel_without_fallback() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(ScrollView::horizontal(RectView::new().size(360.0, 30.0)).frame_size(120.0, 30.0))
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 30.0));

    assert!(!dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -60.0, 20.0, 15.0)
    ));

    let offsets = collect_scroll_offsets(&container);
    assert_eq!(offsets[0], ScrollOffset::ZERO);
}

#[test]
fn cross_axis_fallback_maps_vertical_wheel_to_horizontal_scroll() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::horizontal(RectView::new().size(360.0, 30.0))
                .wheel_behavior(ScrollWheelBehavior::CrossAxisFallback)
                .frame_size(120.0, 30.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 30.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -60.0, 20.0, 15.0)
    ));

    let offsets = collect_scroll_offsets(&container);
    assert_eq!(offsets[0].x, 60.0);
}

fn find_scroll_view_momentum_state(container: &ViewContainer) -> Option<bool> {
    fn find(node: &dyn AnyElement) -> Option<bool> {
        if let Some(scroll_view) = node.as_any().downcast_ref::<ScrollViewElement>() {
            return Some(scroll_view.is_momentum_active());
        }
        for child in node.children() {
            if let Some(active) = find(child.as_ref()) {
                return Some(active);
            }
        }
        None
    }
    container.reconciler.root().and_then(find)
}

#[test]
fn trackpad_gesture_end_after_flick_leaves_momentum_active() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(ScrollView::vertical(RectView::new().size(120.0, 1200.0)).frame_size(120.0, 200.0))
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 200.0));

    dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomStart {
            x: 20.0,
            y: 16.0,
            timestamp: EventTimestamp::now(),
        },
    );
    for _ in 0..5 {
        dispatch_gesture(
            &mut container,
            PointerGestureEvent::PanZoomUpdate {
                pan_delta: (0.0, -50.0),
                scale_delta: 0.0,
                x: 20.0,
                y: 16.0,
                timestamp: EventTimestamp::now(),
            },
        );
    }
    dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomEnd {
            x: 20.0,
            y: 16.0,
            timestamp: EventTimestamp::now(),
        },
    );

    assert_eq!(find_scroll_view_momentum_state(&container), Some(true));
}

#[test]
fn mounted_trackpad_cancel_recovers_rubber_band_without_momentum() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().size(120.0, 1200.0))
                .physics(ScrollPhysics {
                    rubber_band: true,
                    max_overscroll: 100.0,
                    ..ScrollPhysics::default()
                })
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(120.0, 200.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 200.0));
    let start = EventTimestamp::now();

    let _ = dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomStart {
            x: 20.0,
            y: 16.0,
            timestamp: start,
        },
    );
    assert!(dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, 50.0),
            scale_delta: 0.0,
            x: 20.0,
            y: 16.0,
            timestamp: EventTimestamp {
                instant: start.instant + Duration::from_millis(16),
                tick: start.tick + 1,
            },
        },
    ));
    assert!(collect_scroll_offsets(&container)[0].y < 0.0);

    assert!(dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomCancel {
            x: 20.0,
            y: 16.0,
            timestamp: EventTimestamp {
                instant: start.instant + Duration::from_millis(32),
                tick: start.tick + 2,
            },
        },
    ));

    assert_eq!(collect_scroll_offsets(&container)[0].y, 0.0);
    assert_eq!(find_scroll_view_momentum_state(&container), Some(false));
    assert!(container.pointer_gesture_latch.is_none());
}

#[test]
fn momentum_value_ticks_advance_without_recomposing_the_root_factory() {
    let factory_calls = Arc::new(AtomicUsize::new(0));
    let calls_for_factory = Arc::clone(&factory_calls);
    let view_factory: ViewFactory = Box::new(move || {
        calls_for_factory.fetch_add(1, Ordering::SeqCst);
        Box::new(
            ScrollView::vertical(RectView::new().size(120.0, 50_000.0))
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(120.0, 200.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 200.0));
    assert_eq!(factory_calls.load(Ordering::SeqCst), 1);

    let start = std::time::Instant::now();
    let timestamp_at = |elapsed_ms: u64| EventTimestamp {
        instant: start + Duration::from_millis(elapsed_ms),
        tick: elapsed_ms,
    };
    let update_at = |delta_y: f32, elapsed_ms: u64| PointerGestureEvent::PanZoomUpdate {
        pan_delta: (0.0, delta_y),
        scale_delta: 0.0,
        x: 20.0,
        y: 16.0,
        timestamp: timestamp_at(elapsed_ms),
    };

    let _ = dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomStart {
            x: 20.0,
            y: 16.0,
            timestamp: timestamp_at(0),
        },
    );
    for i in 1..=6_u64 {
        assert!(dispatch_gesture(&mut container, update_at(-60.0, i * 16)));
    }
    let _ = dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomEnd {
            x: 20.0,
            y: 16.0,
            timestamp: timestamp_at(112),
        },
    );
    assert_eq!(find_scroll_view_momentum_state(&container), Some(true));

    let direct_offset = collect_scroll_offsets(&container)[0].y;
    let calls_before_motion = factory_calls.load(Ordering::SeqCst);
    let full_before_motion = container.full_relayout_passes();
    let scheduler = container.scheduler().clone();
    let mut advanced_during_motion = false;
    let mut settled = false;

    // Mirror the production frame order. Controller and passive momentum
    // tickers schedule layout, which consumes the pending absolute offset.
    // A nonterminal value tick must not also dirty the rebuild registry. The
    // terminal status edge deliberately marks the retained ScrollView once so
    // final ownership state reconciles without rebuilding the root blueprint.
    for frame in 0..=160_u64 {
        let now = start + Duration::from_millis(112 + frame * 16);
        container.set_animation_time(now);
        scheduler.clone().handle_begin_frame(now);

        let active_after_tick =
            find_scroll_view_momentum_state(&container).expect("scroll view remains mounted");
        let calls_before_rebuild = factory_calls.load(Ordering::SeqCst);
        let rebuilt = container.rebuild();
        let calls_after_rebuild = factory_calls.load(Ordering::SeqCst);
        if active_after_tick {
            assert!(!rebuilt, "a nonterminal momentum tick must not rebuild");
            assert_eq!(
                calls_after_rebuild, calls_before_rebuild,
                "a nonterminal momentum value tick recomposed the root factory",
            );
        }

        container.layout();
        if active_after_tick {
            assert_eq!(
                container.full_relayout_passes(),
                full_before_motion,
                "nonterminal momentum ticks must relayout the scroll boundary incrementally",
            );
        }
        let offset = collect_scroll_offsets(&container)[0].y;
        advanced_during_motion |= active_after_tick && offset > direct_offset + 0.5;
        let _ = container.render();
        scheduler.handle_post_frame_callbacks();

        if !find_scroll_view_momentum_state(&container)
            .expect("scroll view remains mounted after layout")
        {
            settled = true;
            break;
        }
    }

    assert!(
        advanced_during_motion,
        "layout-driven momentum ticks must still advance the scroll offset: direct={direct_offset}, final={}, full_passes={}, layout_pending={}",
        collect_scroll_offsets(&container)[0].y,
        container.full_relayout_passes(),
        container.dirty_registry.has_layout_changed(),
    );
    assert!(
        settled,
        "momentum must settle within the bounded frame budget"
    );
    assert!(collect_scroll_offsets(&container)[0].y > direct_offset + 0.5);
    assert_eq!(
        factory_calls.load(Ordering::SeqCst),
        calls_before_motion,
        "retained momentum ownership must reconcile without recomposing the root blueprint",
    );
}

#[test]
fn os_inertia_tail_after_gesture_end_keeps_momentum_idle() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(ScrollView::vertical(RectView::new().size(120.0, 1200.0)).frame_size(120.0, 200.0))
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 200.0));

    dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomStart {
            x: 20.0,
            y: 16.0,
            timestamp: EventTimestamp::now(),
        },
    );
    for _ in 0..5 {
        dispatch_gesture(
            &mut container,
            PointerGestureEvent::PanZoomUpdate {
                pan_delta: (0.0, -50.0),
                scale_delta: 0.0,
                x: 20.0,
                y: 16.0,
                timestamp: EventTimestamp::now(),
            },
        );
    }
    dispatch_gesture(
        &mut container,
        PointerGestureEvent::PanZoomEnd {
            x: 20.0,
            y: 16.0,
            timestamp: EventTimestamp::now(),
        },
    );
    assert_eq!(find_scroll_view_momentum_state(&container), Some(true));
    // An OS-inertia tail is a new phase-less pixel signal after gesture End;
    // it suppresses the pending synthetic decay.
    dispatch_signal(&mut container, scroll_pixels(0.0, -10.0, 20.0, 16.0));
    assert_eq!(find_scroll_view_momentum_state(&container), Some(false));
}

#[test]
fn wheel_sequence_tail_consumes_pending_decay_and_advances_every_nonzero_sample() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().size(120.0, 1200.0))
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(120.0, 200.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 200.0));
    let base = EventTimestamp::now();

    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            31,
            PointerGestureEvent::PanZoomStart {
                x: 20.0,
                y: 16.0,
                timestamp: base,
            },
        ),
    );
    for step in 1..=5_u64 {
        assert!(dispatch_wheel_sequence(
            &mut container,
            wheel_direct(
                31,
                PointerGestureEvent::PanZoomUpdate {
                    pan_delta: (0.0, -20.0),
                    scale_delta: 0.0,
                    x: 20.0,
                    y: 16.0,
                    timestamp: timestamp_after(base, step * 8),
                },
            ),
        ));
    }
    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            31,
            PointerGestureEvent::PanZoomEnd {
                x: 20.0,
                y: 16.0,
                timestamp: timestamp_after(base, 48),
            },
        ),
    );
    assert_eq!(find_scroll_view_momentum_state(&container), Some(true));

    let mut previous = collect_scroll_offsets(&container)[0].y;
    for (phase, millis) in [
        (PointerMomentumPhase::Start, 49),
        (PointerMomentumPhase::Update, 50),
        (PointerMomentumPhase::End, 51),
    ] {
        assert!(dispatch_wheel_sequence(
            &mut container,
            wheel_tail(31, phase, -10.0, 20.0, 16.0, timestamp_after(base, millis)),
        ));
        let current = collect_scroll_offsets(&container)[0].y;
        assert!(
            current > previous,
            "every nonzero OS-tail sample must advance exactly once: phase={phase:?}, previous={previous}, current={current}",
        );
        previous = current;
    }
    assert_eq!(find_scroll_view_momentum_state(&container), Some(false));
}

#[test]
fn wheel_sequence_tail_stays_on_translated_scroll_target() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            HStack::new((
                ScrollView::vertical(RectView::new().size(120.0, 600.0))
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .frame_size(120.0, 100.0),
                ScrollView::vertical(RectView::new().size(120.0, 600.0))
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .frame_size(120.0, 100.0),
            ))
            .spacing(0.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(240.0, 100.0));
    let base = EventTimestamp::now();

    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            32,
            PointerGestureEvent::PanZoomStart {
                x: 40.0,
                y: 40.0,
                timestamp: base,
            },
        ),
    );
    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            32,
            PointerGestureEvent::PanZoomUpdate {
                pan_delta: (0.0, -40.0),
                scale_delta: 0.0,
                x: 40.0,
                y: 40.0,
                timestamp: timestamp_after(base, 8),
            },
        ),
    );
    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            32,
            PointerGestureEvent::PanZoomEnd {
                x: 40.0,
                y: 40.0,
                timestamp: timestamp_after(base, 16),
            },
        ),
    );
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![ScrollOffset::new(0.0, 40.0), ScrollOffset::ZERO]
    );

    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_tail(
            32,
            PointerMomentumPhase::Start,
            -10.0,
            180.0,
            40.0,
            timestamp_after(base, 17),
        ),
    );

    assert_eq!(
        collect_scroll_offsets(&container),
        vec![ScrollOffset::new(0.0, 50.0), ScrollOffset::ZERO]
    );
}

#[test]
fn nested_wheel_momentum_chains_only_within_original_branch() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    ScrollView::vertical(RectView::new().size(120.0, 300.0))
                        .scrollbar_visibility(ScrollbarVisibility::Hidden)
                        .frame_size(120.0, 80.0),
                    ScrollView::vertical(RectView::new().size(120.0, 300.0))
                        .scrollbar_visibility(ScrollbarVisibility::Hidden)
                        .frame_size(120.0, 80.0),
                    RectView::new().size(120.0, 300.0),
                ))
                .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(120.0, 100.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(120.0, 100.0));
    let base = EventTimestamp::now();

    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            33,
            PointerGestureEvent::PanZoomStart {
                x: 40.0,
                y: 40.0,
                timestamp: base,
            },
        ),
    );
    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            33,
            PointerGestureEvent::PanZoomUpdate {
                pan_delta: (0.0, -1_000.0),
                scale_delta: 0.0,
                x: 40.0,
                y: 40.0,
                timestamp: timestamp_after(base, 8),
            },
        ),
    );
    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            33,
            PointerGestureEvent::PanZoomEnd {
                x: 40.0,
                y: 40.0,
                timestamp: timestamp_after(base, 16),
            },
        ),
    );
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![
            ScrollOffset::ZERO,
            ScrollOffset::new(0.0, 220.0),
            ScrollOffset::ZERO
        ]
    );

    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_tail(
            33,
            PointerMomentumPhase::Start,
            -1_000.0,
            40.0,
            90.0,
            timestamp_after(base, 17),
        ),
    );
    let offsets = collect_scroll_offsets(&container);
    assert!(
        offsets[0].y > 0.0,
        "the original branch ancestor must chain the tail: {offsets:?}"
    );
    assert_eq!(offsets[1].y, 220.0);
    assert_eq!(
        offsets[2],
        ScrollOffset::ZERO,
        "the sibling under the pointer must never receive the tail"
    );
}

#[test]
fn ordinary_signal_after_wheel_end_fresh_targets_and_clears_handoff() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            HStack::new((
                ScrollView::vertical(RectView::new().size(120.0, 600.0))
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .frame_size(120.0, 100.0),
                ScrollView::vertical(RectView::new().size(120.0, 600.0))
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .frame_size(120.0, 100.0),
            ))
            .spacing(0.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(240.0, 100.0));
    let base = EventTimestamp::now();

    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            34,
            PointerGestureEvent::PanZoomStart {
                x: 40.0,
                y: 40.0,
                timestamp: base,
            },
        ),
    );
    let _ = dispatch_wheel_sequence(
        &mut container,
        wheel_direct(
            34,
            PointerGestureEvent::PanZoomEnd {
                x: 40.0,
                y: 40.0,
                timestamp: timestamp_after(base, 8),
            },
        ),
    );

    assert!(dispatch_signal(
        &mut container,
        PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -20.0 },
            x: 180.0,
            y: 40.0,
            timestamp: timestamp_after(base, 9),
        },
    ));
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![ScrollOffset::ZERO, ScrollOffset::new(0.0, 20.0)]
    );

    assert!(!dispatch_wheel_sequence(
        &mut container,
        wheel_tail(
            34,
            PointerMomentumPhase::Start,
            -10.0,
            40.0,
            40.0,
            timestamp_after(base, 10),
        ),
    ));
    assert_eq!(
        collect_scroll_offsets(&container),
        vec![ScrollOffset::ZERO, ScrollOffset::new(0.0, 20.0)]
    );
}

#[test]
fn lazy_vstack_scrolls_when_pointer_is_over_interactive_row() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            LazyVStack::new(
                (0..100).collect::<Vec<_>>(),
                32.0,
                button_row as ButtonRowFactory,
            )
            .frame_size(200.0, 96.0),
        )
    });
    let mut container = mounted_container(view_factory, Size::new(200.0, 96.0));

    assert!(dispatch_signal(
        &mut container,
        scroll_pixels(0.0, -64.0, 40.0, 16.0)
    ));

    let offset = find_lazy_button_list_offset(&container).expect("lazy list should be present");
    assert_eq!(offset, 64.0);
}
