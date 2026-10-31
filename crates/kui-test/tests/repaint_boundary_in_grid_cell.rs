//! A repaint boundary inside a virtual-grid cell: quiet frames replay its
//! capture, and a theme change takes a new one in the frame of the change,
//! whoever describes the cell and whenever.

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, LayoutCtx, RebuildOutcome, View,
    VisualModifiers,
};
use kui::composites::{
    AxisExtents, GridCell, GridChangeSet, GridContentUpdate, ScrollPhysics, ScrollbarVisibility,
    TableIndex, VirtualGrid, VirtualGridElement,
};
use kui::environment::{SystemColorScheme, ThemeController, ThemeMode, ThemeSelection};
use kui::frame::Lane;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::render::{BoundaryCaptureId, Primitive, RenderContext};
use kui::state::Observable;
use kui::style::Color;
use kui::{CanvasView, Reactive, ReactiveContext};
use kui_test::Harness;

const CELL_W: f32 = 80.0;
const CELL_H: f32 = 60.0;

/// Red until its palette is switched on, green after.
fn theme() -> ThemeController<bool, Color> {
    ThemeController::new(
        ThemeSelection::new(ThemeMode::Light, false),
        SystemColorScheme::Light,
        |selection, _| {
            if selection.palette {
                Color::GREEN
            } else {
                Color::RED
            }
        },
    )
}

/// A one-cell grid. The cell is a boundary over one retained canvas that reads
/// the theme colour when it renders, so every description of the cell compares
/// equal and only the capture can go stale.
fn grid_with_theme_reading_boundary_cell() -> VirtualGrid {
    let one = |extent: f32| AxisExtents::uniform(TableIndex::new(1), f64::from(extent)).unwrap();
    let body = CanvasView::new(|cx, size| {
        cx.fill_rect(Rect::new(Point::ZERO, size), *cx.theme::<Color>().unwrap());
    });
    VirtualGrid::new(one(CELL_H), one(CELL_W), move |cell| {
        Some(GridCell::coordinate(
            cell,
            Box::new(body.clone().repaint_boundary()) as Box<dyn AnyView>,
        ))
    })
    .physics(ScrollPhysics::disabled())
    .scrollbar_visibility(ScrollbarVisibility::Hidden)
}

/// The cell's capture id and the solid fills of the frame.
fn frame(h: &mut Harness) -> (BoundaryCaptureId, Vec<Color>) {
    fn fills(primitives: &[Primitive], out: &mut Vec<Color>) {
        for primitive in primitives {
            match primitive {
                Primitive::Rect(rect) => out.extend(rect.fill.as_ref().and_then(|p| p.as_solid())),
                Primitive::Group(group) => fills(&group.primitives, out),
                _ => {}
            }
        }
    }
    let (primitives, _, slices) = h.render_owned_recording();
    assert_eq!(slices.len(), 1, "the cell's boundary records one slice");
    let mut seen = Vec::new();
    fills(&primitives, &mut seen);
    (slices[0].capture_id, seen)
}

/// Run a quiet frame, one a window draws when something outside the tree asks
/// for it, and check that it is a new frame: a slot that publishes nothing
/// leaves the last frame captured, whose capture id matches trivially.
#[track_caller]
fn quiet_frame(h: &mut Harness) {
    let published = h.frames_rendered();
    h.request_frame(Lane::Paint);
    h.pump();
    assert_eq!(
        h.frames_rendered(),
        published + 1,
        "the quiet frame must be a new frame, not the last one read again"
    );
}

/// Owns a grid the way a table does: it never rebuilds the grid, and hands it
/// each new content revision while it lays out, so the grid describes its
/// retained cells again at layout time.
struct LayoutTimeOwner {
    grid: VirtualGrid,
    revision: u64,
}
struct LayoutTimeOwnerElement {
    id: ElementId,
    grid: [ElementNode; 1],
    bounds: [Rect; 1],
    dirty: DirtyFlags,
    revision: u64,
    applied: u64,
}
impl View for LayoutTimeOwner {
    type Element = LayoutTimeOwnerElement;
    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        LayoutTimeOwnerElement {
            id: ElementId::new(),
            grid: [self.grid.build_any(ctx)],
            bounds: [Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
            revision: self.revision,
            applied: self.revision,
        }
    }
    fn rebuild(&self, el: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(el, ctx).any_change()
    }
    fn rebuild_outcome(&self, el: &mut Self::Element, _: &mut BuildContext) -> RebuildOutcome {
        el.dirty.clear_rebuild();
        if el.revision == self.revision {
            return RebuildOutcome::NoChange;
        }
        el.revision = self.revision;
        RebuildOutcome::ContentChanged
    }
}
impl Element for LayoutTimeOwnerElement {
    fn layout(&mut self, c: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.applied < self.revision {
            self.applied = self.revision;
            self.grid[0]
                .as_element_mut()
                .as_any_mut()
                .downcast_mut::<VirtualGridElement>()
                .expect("the owner's child is its grid")
                .apply_content_update(GridContentUpdate::new(
                    self.revision,
                    GridChangeSet::reset(),
                ))
                .unwrap();
            // The grid sizes itself from its constraints alone, so nothing
            // else would lay it out again to take the revision in.
            ctx.mark_needs_layout(self.grid[0].element_id());
        }
        let size = ctx.layout_child(&mut self.grid[0], c, true);
        self.bounds[0] = Rect::new(Point::ZERO, size);
        size
    }
    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.grid[0].render(ctx, size);
    }
    fn element_id(&self) -> ElementId {
        self.id
    }
    fn children(&self) -> &[ElementNode] {
        &self.grid
    }
    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.grid
    }
    fn cached_child_bounds(&self) -> &[Rect] {
        &self.bounds
    }
    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }
    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

#[test]
fn boundary_in_a_grid_cell_replays_its_capture_on_quiet_frames() {
    let mut h = Harness::builder()
        .size(CELL_W, CELL_H)
        .build(|| Box::new(grid_with_theme_reading_boundary_cell()));
    h.container_mut().set_theme_controller(theme().erased());
    h.pump_until_idle();
    let (first, _) = frame(&mut h);
    for quiet in 1..=3 {
        quiet_frame(&mut h);
        assert_eq!(
            frame(&mut h).0,
            first,
            "quiet frame {quiet} must replay the cell's capture"
        );
    }
}

#[test]
fn theme_change_recaptures_a_boundary_in_a_retained_grid_cell() {
    let theme = theme();
    let mut h = Harness::builder()
        .size(CELL_W, CELL_H)
        .build(|| Box::new(grid_with_theme_reading_boundary_cell()));
    h.container_mut().set_theme_controller(theme.erased());
    h.pump_until_idle();
    let (before, fills) = frame(&mut h);
    assert_eq!(fills, [Color::RED]);
    quiet_frame(&mut h);
    assert_eq!(
        frame(&mut h).0,
        before,
        "the cell replays before the change"
    );

    theme.set_palette(true);
    h.pump_until_idle();
    let (after, fills) = frame(&mut h);
    assert_ne!(after, before, "the frame of the change takes a new capture");
    assert_eq!(fills, [Color::GREEN]);
}

#[test]
fn theme_change_recaptures_a_cell_its_grid_describes_again_at_layout_time() {
    let theme = theme();
    let revision = Observable::new(0_u64);
    let state = revision.clone();
    let mut h = Harness::builder().size(CELL_W, CELL_H).build(move || {
        let state = state.clone();
        Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
            LayoutTimeOwner {
                grid: grid_with_theme_reading_boundary_cell(),
                revision: cx.read(&state),
            }
        }))
    });
    h.container_mut().set_theme_controller(theme.erased());
    h.pump_until_idle();
    revision.set(1);
    h.pump_until_idle();
    let (before, fills) = frame(&mut h);
    assert_eq!(fills, [Color::RED]);
    quiet_frame(&mut h);
    assert_eq!(
        frame(&mut h).0,
        before,
        "the cell replays before the change"
    );

    // The theme changes in the frame in which the owner hands its grid a new
    // revision: the retained cell is described again while the grid lays out,
    // after the pass that knew about the theme has ended.
    theme.set_palette(true);
    revision.set(2);
    h.pump_until_idle();
    let (after, fills) = frame(&mut h);
    assert_eq!(
        fills,
        [Color::GREEN],
        "the old theme's capture was replayed"
    );
    assert_ne!(after, before);
}
