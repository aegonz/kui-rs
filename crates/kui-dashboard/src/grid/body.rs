//! The grid's lanes: Build names the tiles, Measure sizes them, Place
//! puts them on their cells and publishes the geometry.

use std::marker::PhantomData;

use kui_core::layout::{Constraints, Size};
use kui_core::phase::{Body, BuildCx, MeasureCx, PlaceCx, Rd, StateId, lane};
use kui_widgets::{Lay, Ui, WidgetProps};

use super::{DashGrid, Geometry};
use crate::frame::TileFrame;
use crate::spec::Breakpoints;
use crate::state::{DashState, at};
use crate::tile::Rect;
use crate::tiles::Tiles;

/// The grid's body.
///
/// - **Build** reads the tiles and names a frame for each, keyed by its
///   id, in draw order; it never reads its constraints, so a resize builds
///   nothing.
/// - **Measure** works the geometry out from its constraints and the
///   scale, measures each tile tight to its box, and is as tall as the
///   rows. It keeps nothing: a dry query above the dashboard leaves the
///   grid as it was.
/// - **Place** works the geometry out again from the size it was given,
///   puts each tile on its cells, and publishes the geometry when it
///   changed or the grid shows another state, for the calls and handlers
///   that work in grid space.
///
/// Each reads one part of the state: Build the tiles, Measure the spans
/// and the rows, Place the cells.
pub struct GridBody<A> {
    /// The tiles' slots in child order, as Build named them.
    order: Vec<u16>,
    /// The state and the geometry last published to it: a state the grid
    /// is rebound to gets its geometry, even an equal one.
    published: Option<(StateId<DashState>, Geometry)>,
    tiles: PhantomData<fn() -> A>,
}

impl<A> GridBody<A> {
    pub(crate) const fn new() -> Self {
        Self {
            order: Vec::new(),
            published: None,
            tiles: PhantomData,
        }
    }
}

impl<A: Tiles> Body for GridBody<A> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let grid = rd.widget::<DashGrid<A>>();
        let members = rd.local(&rd.state(grid.state).members);
        self.order.clear();
        self.order.extend(members.iter().map(|member| member.slot));
        let mut ui = Ui::with_reader(cx.kids(), rd, grid.look);
        for member in members {
            ui.add(
                TileFrame {
                    tiles: grid.tiles,
                    id: member.id,
                    kind: member.kind,
                    scroll: member.scroll,
                }
                .key(member.id.get()),
            );
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let state = rd.state(rd.widget::<DashGrid<A>>().state);
        let spec = rd.local(&state.spec);
        let max = cx.constraints().max.width;
        let geometry = Geometry::new(spec, max, cx.scale());
        let breakpoint = geometry.breakpoint();
        let spans = rd.local(&state.spans);
        let capacity = spans.len() / Breakpoints::MAX;
        let mut next = cx.first_child();
        for &slot in &self.order {
            let Some(child) = next else { break };
            next = cx.next_sibling(child);
            let [w, h] = spans[at(capacity, breakpoint, slot)];
            let [_, _, wpx, hpx] = geometry.rect_px(Rect::new(0, 0, w, h));
            let size = Size::new(geometry.points(wpx), geometry.points(hpx));
            cx.measure(child, Constraints::tight(size));
        }
        let rows = rd.local(&state.extent)[breakpoint];
        let width = if max.is_finite() {
            max.max(0.0)
        } else {
            spec.min_width()
        };
        Size::new(width, geometry.points(geometry.height_px(rows)))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let id = rd.widget::<DashGrid<A>>().state;
        let state = rd.state(id);
        let geometry = Geometry::new(rd.local(&state.spec), cx.size().width, cx.scale());
        let breakpoint = geometry.breakpoint();
        let cells = rd.local(&state.cells);
        let capacity = cells.len() / Breakpoints::MAX;
        let mut next = cx.first_child();
        for &slot in &self.order {
            let Some(child) = next else { break };
            next = cx.next_sibling(child);
            let [x, y] = cells[at(capacity, breakpoint, slot)];
            let [xpx, ypx, _, _] = geometry.rect_px(Rect::new(x, y, 1, 1));
            cx.place(child, geometry.points(xpx), geometry.points(ypx));
        }
        if self.published != Some((id, geometry)) {
            self.published = Some((id, geometry));
            // Untracked: the write marks nothing.
            cx.update(id, move |state: &mut DashState, _marks| {
                state.model.get_mut().geometry = Some(geometry);
            });
        }
    }
}
