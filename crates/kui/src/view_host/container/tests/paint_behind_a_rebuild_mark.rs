//! A paint mark that reaches an element in the same frame as a rebuild mark
//! is painted through a repaint boundary, whichever mark came first.
//!
//! The element paints from a source that marks it for paint, while the view
//! that describes it compares equal, so its rebuild reports no change. A
//! rebuild mark sets no paint aggregate on the path above the element, and a
//! boundary above it replays unless the paint mark sets that aggregate.

use super::*;
use crate::component::{DirtyFlags, RebuildOutcome};
use crate::composites::{CheckboxElement, CheckboxStyle};
use crate::frame::Lane;
use crate::render::{BoundaryCaptureId, Primitive};
use std::sync::atomic::{AtomicU8, AtomicU32};

/// A leaf with dirty flags whose green channel is read from shared state at
/// paint. Its view describes nothing that changes.
#[derive(Clone)]
struct Swatch {
    id: ElementId,
    green: Arc<AtomicU8>,
    rebuilds: Arc<AtomicU32>,
}

struct SwatchElement {
    id: ElementId,
    green: Arc<AtomicU8>,
    dirty: DirtyFlags,
}

impl View for Swatch {
    type Element = SwatchElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        SwatchElement {
            id: self.id,
            green: Arc::clone(&self.green),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        _element: &mut Self::Element,
        _ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        self.rebuilds.fetch_add(1, Ordering::Relaxed);
        RebuildOutcome::NoChange
    }
}

impl Element for SwatchElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let colour = swatch_colour(self.green.load(Ordering::Relaxed));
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
}

const fn swatch_colour(green: u8) -> Color {
    Color::rgb(11, green, 9)
}

/// `stage` beside a fixed rect, inside a repaint boundary, with its first
/// capture taken and checked to replay.
fn mounted(
    stage: impl Fn() -> Box<dyn AnyView> + Send + 'static,
) -> (ViewContainer, BoundaryCaptureId) {
    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            HStack::new((
                DynView::new(stage()),
                RectView::filled(Color::BLUE).size(17.0, 19.0),
            ))
            .repaint_boundary(),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    container.resize(Size::new(200.0, 100.0));
    let (first, _) = frame(&mut container);
    assert_eq!(frame(&mut container).0, first, "a settled stage replays");
    (container, first)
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
fn a_paint_mark_and_a_rebuild_mark_in_one_frame_are_painted_through_the_boundary() {
    for paint_first in [false, true] {
        let swatch = Swatch {
            id: ElementId::new(),
            green: Arc::default(),
            rebuilds: Arc::default(),
        };
        let view = swatch.clone();
        let (mut container, first) = mounted(move || Box::new(view.clone()));
        let settled = swatch.rebuilds.load(Ordering::Relaxed);
        let registry = container.dirty_registry();

        swatch.green.store(7, Ordering::Relaxed);
        if paint_first {
            registry.mark_lane(swatch.id, Lane::Paint);
            registry.mark_dirty(swatch.id);
        } else {
            registry.mark_dirty(swatch.id);
            registry.mark_lane(swatch.id, Lane::Paint);
        }

        let (capture, painted) = frame(&mut container);
        assert_eq!(
            swatch.rebuilds.load(Ordering::Relaxed),
            settled + 1,
            "paint first: {paint_first}"
        );
        assert_eq!(
            rects_with_fill(&painted, swatch_colour(7)).len(),
            1,
            "paint first: {paint_first}"
        );
        assert_ne!(capture, first, "paint first: {paint_first}");
        assert_eq!(
            frame(&mut container).0,
            capture,
            "then the stage replays (paint first: {paint_first})"
        );
    }
}

// The rebuild mark is the one a write to the checkbox's focus cell makes; the
// check state is painted from the binding, whose write marks the checkbox for
// paint and for its accessibility node.
#[test]
fn a_checkbox_written_behind_a_rebuild_mark_is_painted_through_the_boundary() {
    const CHECKED: Color = Color::rgb(4, 5, 6);
    let fixture = crate::test_redraw::test_redraw_harness();
    let checked = fixture.binding(false);
    let bound = checked.clone();
    let (mut container, first) = mounted(move || {
        Box::new(Checkbox::new(bound.clone()).style(CheckboxStyle {
            background_checked: CHECKED,
            ..CheckboxStyle::default()
        }))
    });

    fn checkbox_id(element: &dyn crate::component::AnyElement) -> Option<ElementId> {
        if element.as_any().is::<CheckboxElement>() {
            return Some(element.element_id());
        }
        element
            .children()
            .iter()
            .find_map(|child| checkbox_id(child.as_ref()))
    }
    let id = checkbox_id(container.reconciler.root().unwrap()).unwrap();

    container.dirty_registry().mark_dirty(id);
    checked.set(true);

    let (capture, painted) = frame(&mut container);
    assert_eq!(rects_with_fill(&painted, CHECKED).len(), 1);
    assert_ne!(capture, first);
    assert_eq!(frame(&mut container).0, capture, "then the stage replays");
}
