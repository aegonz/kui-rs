//! A paint request that reaches an element outside input-event dispatch
//! revokes the captures around it.
//!
//! An accessibility action, a command and a pointer session's callbacks
//! each hand an element (or its session handler) the chance to change what
//! it draws and to ask for paint. Every `RepaintBoundary` between the root
//! and that element then holds a capture of the element as it was, so the
//! frame that follows must take a new capture and record the new paint.

use super::*;
use crate::component::{CommandContext, CommandProvider, DirtyFlags, EventInvalidation};
use crate::gesture::PointerId;
use crate::input::Command;
use crate::interaction::{
    FocusBehavior, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
};
use crate::render::{BoundaryCaptureId, Primitive};
use accesskit::ActionData;

const BEFORE: Color = Color::RED;
const AFTER: Color = Color::GREEN;

/// A leaf that paints `AFTER` once a command or a session callback has
/// recoloured it. Whoever recolours it says so with a paint request only.
#[derive(Clone)]
struct Swatch {
    id: ElementId,
    recoloured: Arc<AtomicBool>,
}

struct SwatchElement {
    id: ElementId,
    recoloured: Arc<AtomicBool>,
    dirty: DirtyFlags,
}

impl View for Swatch {
    type Element = SwatchElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        SwatchElement {
            id: self.id,
            recoloured: Arc::clone(&self.recoloured),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for SwatchElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let colour = if self.recoloured.load(Ordering::Relaxed) {
            AFTER
        } else {
            BEFORE
        };
        ctx.fill_rect(Rect::new(Point::ZERO, size), colour);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }
}

impl CommandProvider for SwatchElement {
    fn on_command(
        &mut self,
        _command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        self.recoloured.store(true, Ordering::Relaxed);
        EventOutcome::redraw()
    }
}

impl Focusable for SwatchElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }
}

/// Recolours its holder from the chosen callback and asks for paint.
struct RecolourHolder {
    on_move: bool,
}

impl RecolourHolder {
    fn recolour(ctx: &mut SessionCtx<'_>) {
        let (swatch, _bounds) = ctx
            .holder_mut::<SwatchElement>()
            .expect("the session's holder is mounted");
        swatch.recoloured.store(true, Ordering::Relaxed);
        ctx.invalidate(EventInvalidation::PAINT);
    }
}

impl SessionHandler for RecolourHolder {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        if self.on_move {
            Self::recolour(ctx);
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        if !self.on_move {
            Self::recolour(ctx);
        }
    }
}

/// Recolours the swatch from the terminal callback of a session the host
/// refused, which gets no access to the tree.
struct RecolourWithoutHolder(Arc<AtomicBool>);

impl SessionHandler for RecolourWithoutHolder {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        assert!(ctx.holder_mut::<SwatchElement>().is_none());
        self.0.store(true, Ordering::Relaxed);
        ctx.invalidate(EventInvalidation::PAINT);
    }
}

fn mounted(view_factory: ViewFactory, size: Size) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(size);
    container.rebuild();
    container.layout();
    container
}

/// A swatch under two nested boundaries: both hold a capture of it.
fn mounted_swatch() -> (ViewContainer, Swatch) {
    let swatch = Swatch {
        id: ElementId::new(),
        recoloured: Arc::new(AtomicBool::new(false)),
    };
    let view = swatch.clone();
    let container = mounted(
        Box::new(move || Box::new(view.clone().repaint_boundary().repaint_boundary())),
        Size::new(80.0, 60.0),
    );
    (container, swatch)
}

fn solid_rect(primitives: &[Primitive], colour: Color) -> Option<Rect> {
    primitives.iter().find_map(|primitive| match primitive {
        Primitive::Rect(rect)
            if rect.fill.as_ref().and_then(|paint| paint.as_solid()) == Some(colour) =>
        {
            Some(rect.world_bounds())
        }
        Primitive::Group(group) => solid_rect(&group.primitives, colour),
        _ => None,
    })
}

/// Run the frame the container asks for and return the outermost boundary's
/// capture with the primitives recorded in that frame.
fn frame(container: &mut ViewContainer) -> (BoundaryCaptureId, Vec<Primitive>) {
    if container.needs_rebuild() {
        container.rebuild();
    }
    if container.needs_layout() {
        container.layout();
    }
    let recording = container.render_recorded();
    assert_eq!(
        recording.boundary_slices().len(),
        1,
        "the outermost boundary records one slice"
    );
    (
        recording.boundary_slices()[0].capture_id,
        recording.primitives().to_vec(),
    )
}

/// The swatch's capture before the route under test, checked to be settled:
/// a second frame replays it.
fn settled_capture(container: &mut ViewContainer) -> BoundaryCaptureId {
    let (first, primitives) = frame(container);
    assert!(solid_rect(&primitives, BEFORE).is_some());
    assert_eq!(frame(container).0, first, "an untouched frame replays");
    first
}

fn assert_recaptured(container: &mut ViewContainer, before: BoundaryCaptureId) {
    let (after, primitives) = frame(container);
    assert_ne!(after, before, "the paint request takes a new capture");
    assert!(
        solid_rect(&primitives, AFTER).is_some(),
        "the same frame records the new paint"
    );
    assert!(solid_rect(&primitives, BEFORE).is_none());
}

fn scroll_view_in_boundary() -> (ViewContainer, accesskit::NodeId, BoundaryCaptureId) {
    let mut container = mounted(
        Box::new(|| {
            Box::new(
                ScrollView::vertical(RectView::filled(BEFORE).size(120.0, 600.0))
                    .repaint_boundary()
                    .frame_size(120.0, 120.0),
            )
        }),
        Size::new(120.0, 120.0),
    );
    let (before, primitives) = frame(&mut container);
    assert_eq!(
        solid_rect(&primitives, BEFORE).map(|rect| rect.origin.y),
        Some(0.0)
    );
    assert_eq!(frame(&mut container).0, before);
    let scroll = container
        .accessibility_tree_update()
        .nodes
        .iter()
        .find_map(|(id, node)| (node.role() == accesskit::Role::ScrollView).then_some(*id))
        .expect("the scroll view is in the accessibility tree");
    (container, scroll, before)
}

fn assert_scrolled_content_recaptured(
    container: &mut ViewContainer,
    before: BoundaryCaptureId,
    expected_y: f32,
) {
    let (after, primitives) = frame(container);
    assert_ne!(after, before, "the scroll takes a new capture");
    assert_eq!(
        solid_rect(&primitives, BEFORE).map(|rect| rect.origin.y),
        Some(expected_y),
        "the same frame records the content at its scrolled position"
    );
}

#[test]
fn accessibility_scroll_down_recaptures_the_enclosing_boundary() {
    let (mut container, scroll, before) = scroll_view_in_boundary();

    let outcome = container.handle_accessibility_action(&ActionRequest {
        action: Action::ScrollDown,
        target_tree: TreeId::ROOT,
        target_node: scroll,
        data: None,
    });
    assert!(outcome.is_handled());
    let scrolled = find_scroll_offset(&container).y;
    assert!(scrolled > 0.0);

    assert_scrolled_content_recaptured(&mut container, before, -scrolled);
}

#[test]
fn accessibility_set_scroll_offset_recaptures_the_enclosing_boundary() {
    let (mut container, scroll, before) = scroll_view_in_boundary();

    let outcome = container.handle_accessibility_action(&ActionRequest {
        action: Action::SetScrollOffset,
        target_tree: TreeId::ROOT,
        target_node: scroll,
        data: Some(ActionData::SetScrollOffset(accesskit::Point::new(
            0.0, 50.0,
        ))),
    });
    assert!(outcome.is_handled());

    assert_scrolled_content_recaptured(&mut container, before, -50.0);
}

fn find_scroll_offset(container: &ViewContainer) -> crate::composites::ScrollOffset {
    fn find(node: &dyn AnyElement) -> Option<crate::composites::ScrollOffset> {
        if let Some(scroll_view) = node
            .as_any()
            .downcast_ref::<crate::composites::ScrollViewElement>()
        {
            return Some(scroll_view.scroll_offset());
        }
        node.children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }
    container
        .reconciler
        .root()
        .and_then(find)
        .expect("the tree holds a scroll view")
}

#[test]
fn command_to_the_focused_element_recaptures_the_enclosing_boundaries() {
    let (mut container, swatch) = mounted_swatch();
    let before = settled_capture(&mut container);
    container.apply_focus_request(swatch.id);
    assert_eq!(container.interaction_state().focused(), Some(swatch.id));
    // Focusing delivers `FocusGained`, which the swatch ignores.
    assert_eq!(frame(&mut container).0, before);

    let outcome = container.dispatch_command(Command::activate());
    assert!(outcome.invalidation.needs_paint());

    assert_recaptured(&mut container, before);
}

#[test]
fn command_delivered_along_a_path_recaptures_the_enclosing_boundaries() {
    let (mut container, swatch) = mounted_swatch();
    let before = settled_capture(&mut container);

    // An assistive-technology click on an element with no press action
    // focuses it and delivers `activate` along its path.
    let outcome = container.handle_accessibility_action(&ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: accesskit::NodeId(swatch.id.raw()),
        data: None,
    });
    assert!(outcome.invalidation.needs_paint());

    assert_recaptured(&mut container, before);
}

fn start_recolour_session(container: &mut ViewContainer, holder: ElementId, on_move: bool) {
    container
        .interaction_state_mut()
        .start_session(PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            holder,
            Point::new(10.0, 10.0),
            Box::new(RecolourHolder { on_move }),
        ));
}

#[test]
fn session_move_that_repaints_its_holder_recaptures_the_enclosing_boundaries() {
    let (mut container, swatch) = mounted_swatch();
    let before = settled_capture(&mut container);
    start_recolour_session(&mut container, swatch.id, true);

    let outcome = container.handle_input_outcome(InputEvent::MouseMoved {
        x: 12.0,
        y: 12.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(outcome.invalidation.needs_paint());

    assert_recaptured(&mut container, before);
}

#[test]
fn session_end_that_repaints_its_holder_recaptures_the_enclosing_boundaries() {
    let (mut container, swatch) = mounted_swatch();
    let before = settled_capture(&mut container);
    start_recolour_session(&mut container, swatch.id, false);

    let outcome = container.handle_input_outcome(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 12.0,
        y: 12.0,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    assert!(outcome.invalidation.needs_paint());
    assert!(!container.interaction_state().has_session());

    assert_recaptured(&mut container, before);
}

#[test]
fn refused_session_that_repaints_on_end_recaptures_around_its_requester() {
    let (mut container, swatch) = mounted_swatch();
    let before = settled_capture(&mut container);

    // A holder that is neither the requester nor one of its ancestors is
    // refused: the host ends the request at once, on the requester's behalf.
    container.begin_session_request_scope(true);
    assert!(
        container
            .session_request_writer(true)
            .expect("live election scope")
            .bind_to(swatch.id)
            .request(PointerSession::exclusive(
                PointerId::mouse_button(MouseButton::Left),
                ElementId::new(),
                Point::new(10.0, 10.0),
                Box::new(RecolourWithoutHolder(Arc::clone(&swatch.recoloured))),
            ))
    );
    let outcome = container
        .finish_session_request_scope(EventTimestamp::now())
        .expect("the refused request is ended");
    assert!(outcome.invalidation.needs_paint());
    assert!(!container.interaction_state().has_session());

    assert_recaptured(&mut container, before);
}
