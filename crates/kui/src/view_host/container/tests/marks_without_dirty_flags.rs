//! A registry mark on an element that keeps no dirty flags reaches the frame.
//!
//! Such an element is rebuilt whenever a pass reaches it and painted whenever
//! its parent paints, so a mark has no flag to set on it. The mark owes the
//! aggregate on the path above the element. Without it the clean ancestors
//! skip the rebuild the mark asked for, and a repaint boundary above the
//! element replays the paint it captured before the mark.

use super::*;
use crate::component::RebuildOutcome;
use crate::frame::Lane;
use crate::render::{BoundaryCaptureId, Primitive};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

/// A leaf without dirty flags. Its red channel is described by the view and
/// taken at rebuild; its green channel is read from shared state at paint.
#[derive(Clone)]
struct Swatch {
    id: ElementId,
    red: Arc<AtomicU8>,
    green: Arc<AtomicU8>,
    rebuilds: Arc<AtomicU32>,
}

struct SwatchElement {
    id: ElementId,
    red: u8,
    green: Arc<AtomicU8>,
}

impl View for Swatch {
    type Element = SwatchElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        SwatchElement {
            id: self.id,
            red: self.red.load(Ordering::Relaxed),
            green: Arc::clone(&self.green),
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
        self.rebuilds.fetch_add(1, Ordering::Relaxed);
        let red = self.red.load(Ordering::Relaxed);
        if element.red == red {
            return RebuildOutcome::NoChange;
        }
        element.red = red;
        RebuildOutcome::ContentChanged
    }
}

impl Element for SwatchElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let colour = swatch_colour(self.red, self.green.load(Ordering::Relaxed));
        ctx.fill_rect(Rect::new(Point::ZERO, size), colour);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

const fn swatch_colour(red: u8, green: u8) -> Color {
    Color::rgb(red, green, 9)
}

/// A swatch beside a fixed rect, inside a repaint boundary, with its first
/// capture taken and checked to replay.
fn mounted_swatch() -> (ViewContainer, Swatch, BoundaryCaptureId) {
    let swatch = Swatch {
        id: ElementId::new(),
        red: Arc::default(),
        green: Arc::default(),
        rebuilds: Arc::default(),
    };
    let view = swatch.clone();
    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            HStack::new((view.clone(), RectView::filled(Color::BLUE).size(17.0, 19.0)))
                .repaint_boundary(),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    container.resize(Size::new(200.0, 100.0));
    let (capture, painted) = frame(&mut container);
    assert_eq!(rects_with_fill(&painted, swatch_colour(0, 0)).len(), 1);
    assert_eq!(frame(&mut container).0, capture, "a settled stage replays");
    (container, swatch, capture)
}

fn frame(container: &mut ViewContainer) -> (BoundaryCaptureId, Vec<Primitive>) {
    container.rebuild();
    if container.needs_layout() {
        container.layout();
    }
    let recorded = container.render_recorded();
    (
        recorded.boundary_slices()[0].capture_id,
        recorded.primitives().to_vec(),
    )
}

#[test]
fn a_paint_mark_is_painted_through_the_boundary_above() {
    let (mut container, swatch, first) = mounted_swatch();

    swatch.green.store(7, Ordering::Relaxed);
    container.dirty_registry().mark_lane(swatch.id, Lane::Paint);

    let (capture, painted) = frame(&mut container);
    assert_eq!(rects_with_fill(&painted, swatch_colour(0, 7)).len(), 1);
    assert_ne!(capture, first);
    assert_eq!(frame(&mut container).0, capture, "then the stage replays");
}

#[test]
fn a_rebuild_mark_rebuilds_the_element_under_its_clean_ancestors() {
    let (mut container, swatch, first) = mounted_swatch();
    let settled = swatch.rebuilds.load(Ordering::Relaxed);

    swatch.red.store(5, Ordering::Relaxed);
    container.dirty_registry().mark_dirty(swatch.id);

    let (capture, painted) = frame(&mut container);
    assert_eq!(swatch.rebuilds.load(Ordering::Relaxed), settled + 1);
    assert_eq!(rects_with_fill(&painted, swatch_colour(5, 0)).len(), 1);
    assert_ne!(capture, first);
    assert_eq!(frame(&mut container).0, capture, "then the stage replays");
}

// A virtual grid keeps no dirty flags and marks its own id for rebuild when a
// scroll run comes to rest. The pass that mark asks for reaches the grid, and
// leaves no mark behind on the cells the grid retains: a boundary in a cell
// that nothing described again goes on replaying its capture.
#[test]
fn a_rebuild_mark_on_a_virtual_grid_leaves_the_boundaries_in_its_cells_replaying() {
    use crate::component::AnyElement;
    use crate::composites::{
        AxisExtents, GridCell, ScrollPhysics, ScrollbarVisibility, TableIndex, VirtualGrid,
        VirtualGridElement,
    };

    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(|| {
        let one =
            |extent: f32| AxisExtents::uniform(TableIndex::new(1), f64::from(extent)).unwrap();
        Box::new(
            VirtualGrid::new(one(60.0), one(80.0), |cell| {
                let body = RectView::filled(Color::BLUE).repaint_boundary();
                Some(GridCell::coordinate(
                    cell,
                    Box::new(body) as Box<dyn AnyView>,
                ))
            })
            .physics(ScrollPhysics::disabled())
            .scrollbar_visibility(ScrollbarVisibility::Hidden),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    container.resize(Size::new(80.0, 60.0));
    let (first, _) = frame(&mut container);
    assert_eq!(frame(&mut container).0, first, "a settled grid replays");

    fn grid_id(element: &dyn AnyElement) -> Option<ElementId> {
        if element.as_any().is::<VirtualGridElement>() {
            return Some(element.element_id());
        }
        element
            .children()
            .iter()
            .find_map(|child| grid_id(child.as_ref()))
    }
    let grid = grid_id(container.reconciler.root().unwrap()).unwrap();
    // A grid's rebuild always reports its content as changed, which is how
    // this test sees that the pass reached it.
    let described = container.reconciler.content_version();
    container.dirty_registry().mark_dirty(grid);
    for quiet in 0..3 {
        assert_eq!(
            frame(&mut container).0,
            first,
            "frame {quiet} after the mark"
        );
    }
    assert_eq!(container.reconciler.content_version(), described + 1);
}
