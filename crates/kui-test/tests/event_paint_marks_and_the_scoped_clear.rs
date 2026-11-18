//! Which paint-flag clear the frame after an input event takes.
//!
//! After every rendered frame the container clears the paint flags. The
//! cheap clear descends only into subtrees whose `descendant_needs_paint`
//! aggregate is set, so it is sound only while every `needs_paint` set since
//! the last clear has that aggregate on its ancestors. Event dispatch used to
//! force the whole-tree clear on the next frame, because a handler's paint
//! outcome (ADR-016's automatic mark) set the flag with no aggregate, and a
//! handler can also call `DirtyFlags::mark_paint` itself. Now the automatic
//! mark sets the aggregate along the delivery path, and the container counts
//! the marks made any other way; only a frame during which one was made takes
//! the whole-tree clear, counted in `Harness::paint_clear_overrides`.
//!
//! Each test builds a tree of flagged leaves with one probe leaf deep in it.
//! The probe snapshots its own `needs_paint` at the start of every render, so
//! a test can see both that the frame after the event repainted it dirty and
//! that the clear after that frame reached it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, LayoutCtx, VStack, View,
};
use kui::frame::Lane;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::render::RenderContext;
use kui_test::Harness;

/// Branches per stack level: `FAN` stacks of `FAN` leaves.
const FAN: usize = 6;

/// Height of every leaf, in logical pixels.
const LEAF_HEIGHT: f32 = 10.0;

/// A leaf as wide as it may be and `LEAF_HEIGHT` tall.
fn leaf_size(constraints: BoxConstraints) -> Size {
    let width = if constraints.has_bounded_width() {
        constraints.max.width
    } else {
        100.0
    };
    constraints.constrain(Size::new(width, LEAF_HEIGHT))
}

/// A flagged leaf with no handlers that cleans its own rebuild flag.
#[derive(Clone)]
struct FlagLeafView;

struct FlagLeafElement {
    id: ElementId,
    dirty: DirtyFlags,
}

impl View for FlagLeafView {
    type Element = FlagLeafElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FlagLeafElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for FlagLeafElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        leaf_size(constraints)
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

/// How the probe asks for paint when the pointer moves over it.
#[derive(Clone, Copy)]
enum PaintRequest {
    /// Return `EventOutcome::redraw()` and let the framework mark it.
    Outcome,
    /// Call `DirtyFlags::mark_paint` itself and return a plain `handled()`:
    /// a mark the dirty registry never sees.
    DirectMark,
}

#[derive(Clone)]
struct ProbeView {
    request: PaintRequest,
    handled_moves: Arc<AtomicUsize>,
    observed_needs_paint: Arc<AtomicBool>,
}

struct ProbeElement {
    id: ElementId,
    request: PaintRequest,
    handled_moves: Arc<AtomicUsize>,
    observed_needs_paint: Arc<AtomicBool>,
    dirty: DirtyFlags,
}

impl View for ProbeView {
    type Element = ProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ProbeElement {
            id: ElementId::new(),
            request: self.request,
            handled_moves: self.handled_moves.clone(),
            observed_needs_paint: self.observed_needs_paint.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for ProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        leaf_size(constraints)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        self.observed_needs_paint
            .store(self.dirty.needs_paint(), Ordering::Relaxed);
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

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }
}

impl EventHandler for ProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if !matches!(event, InputEvent::MouseMoved { .. }) {
            return EventOutcome::ignored();
        }
        self.handled_moves.fetch_add(1, Ordering::Relaxed);
        match self.request {
            PaintRequest::Outcome => EventOutcome::redraw(),
            PaintRequest::DirectMark => {
                self.dirty.mark_paint();
                EventOutcome::handled()
            }
        }
    }
}

struct Probe {
    handled_moves: Arc<AtomicUsize>,
    observed_needs_paint: Arc<AtomicBool>,
}

/// `FAN` stacks of `FAN` leaves; the last leaf of the last stack is the
/// probe. Returns the settled harness, the probe's handles and the centre of
/// the probe in window coordinates.
fn tree_with_probe(request: PaintRequest) -> (Harness, Probe, (f32, f32)) {
    let probe = Probe {
        handled_moves: Arc::new(AtomicUsize::new(0)),
        observed_needs_paint: Arc::new(AtomicBool::new(false)),
    };
    let view = ProbeView {
        request,
        handled_moves: probe.handled_moves.clone(),
        observed_needs_paint: probe.observed_needs_paint.clone(),
    };
    let mut h = Harness::builder()
        .size(800.0, 600.0)
        .record_dispatch(false)
        .build(move || -> Box<dyn AnyView> {
            let stacks: Vec<Box<dyn AnyView>> = (0..FAN)
                .map(|stack| {
                    let leaves: Vec<Box<dyn AnyView>> = (0..FAN)
                        .map(|leaf| {
                            if stack == FAN - 1 && leaf == FAN - 1 {
                                Box::new(view.clone()) as Box<dyn AnyView>
                            } else {
                                Box::new(FlagLeafView) as Box<dyn AnyView>
                            }
                        })
                        .collect();
                    Box::new(VStack::new(leaves)) as Box<dyn AnyView>
                })
                .collect();
            Box::new(VStack::new(stacks))
        });
    h.pump_until_idle();
    // The warmup frames recomposed and took the whole-tree clear; one quiet
    // frame leaves every flag clean.
    h.request_frame(Lane::Paint);
    h.pump();
    let centre_y = ((FAN * FAN - 1) as f32 + 0.5) * LEAF_HEIGHT;
    (h, probe, (5.0, centre_y))
}

fn count_nodes(element: &dyn kui::component::AnyElement) -> u64 {
    1 + element
        .children()
        .iter()
        .map(|child| count_nodes(child.as_element()))
        .sum::<u64>()
}

fn tree_nodes(h: &mut Harness) -> u64 {
    count_nodes(
        h.container_mut()
            .reconciler()
            .root()
            .expect("the tree mounted"),
    )
}

/// Run one requested paint frame and return the paint-clear visits it made.
fn paint_frame_clear_visits(h: &mut Harness) -> u64 {
    let before = h.paint_clear_visits();
    h.request_frame(Lane::Paint);
    h.pump();
    h.paint_clear_visits() - before
}

#[test]
fn a_dispatch_that_marks_nothing_does_not_poison() {
    let (mut h, probe, _) = tree_with_probe(PaintRequest::Outcome);
    let quiet = paint_frame_clear_visits(&mut h);

    // Over the first leaf, which has no handler: nothing asks for paint.
    let _ = h.move_mouse_unpumped(5.0, LEAF_HEIGHT * 0.5);
    let after_move = paint_frame_clear_visits(&mut h);

    assert_eq!(probe.handled_moves.load(Ordering::Relaxed), 0);
    assert_eq!(
        after_move, quiet,
        "a dispatch that set no paint flag must leave the next clear scoped: {after_move} \
         visits after the move, {quiet} on a quiet frame"
    );
}

#[test]
fn a_handler_paint_mark_is_cleared_by_the_scoped_clear() {
    let (mut h, probe, (x, y)) = tree_with_probe(PaintRequest::Outcome);
    let nodes = tree_nodes(&mut h);

    let overrides = h.paint_clear_overrides();
    let _ = h.move_mouse_unpumped(x, y);
    let clear_visits = paint_frame_clear_visits(&mut h);
    assert!(
        probe.handled_moves.load(Ordering::Relaxed) > 0,
        "the move must reach the probe"
    );
    assert!(
        probe.observed_needs_paint.load(Ordering::Relaxed),
        "the frame after the move must render the probe paint-dirty"
    );
    assert_eq!(
        h.paint_clear_overrides(),
        overrides,
        "a paint outcome makes no uncovered mark"
    );
    assert!(
        clear_visits < nodes,
        "a paint outcome must be reachable by the scoped clear, not force the whole-tree \
         clear: {clear_visits} visits in a {nodes}-node tree"
    );

    let _ = paint_frame_clear_visits(&mut h);
    assert!(
        !probe.observed_needs_paint.load(Ordering::Relaxed),
        "the scoped clear must have cleared the probe's paint flag"
    );
}

#[test]
fn a_direct_paint_mark_in_a_handler_forces_the_full_clear() {
    let (mut h, probe, (x, y)) = tree_with_probe(PaintRequest::DirectMark);
    let nodes = tree_nodes(&mut h);

    let overrides = h.paint_clear_overrides();
    let _ = h.move_mouse_unpumped(x, y);
    let clear_visits = paint_frame_clear_visits(&mut h);
    assert_eq!(
        h.paint_clear_overrides(),
        overrides + 1,
        "the mark count, not the classification, forced this clear"
    );
    assert!(
        probe.handled_moves.load(Ordering::Relaxed) > 0,
        "the move must reach the probe"
    );
    assert!(
        probe.observed_needs_paint.load(Ordering::Relaxed),
        "the frame after the move must render the probe paint-dirty"
    );
    assert!(
        clear_visits >= nodes,
        "a mark made outside the registry and the paint outcome carries no aggregate, so \
         the clear must walk the whole tree: {clear_visits} visits in a {nodes}-node tree"
    );

    let _ = paint_frame_clear_visits(&mut h);
    assert!(
        !probe.observed_needs_paint.load(Ordering::Relaxed),
        "the clear after the move's frame must have cleared the probe's paint flag"
    );
}
