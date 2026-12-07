//! [`Dashboard`]: the widget an app names, a page `Scroll` holding the
//! grid.

use std::marker::PhantomData;

use kui_core::layout::{Constraints, Size};
use kui_core::node::MountSpec;
use kui_core::phase::{Body, BuildCx, MeasureCx, Rd, StateId, lane};
use kui_widgets::{ScrollState, Ui, Widget, WidgetProps};

use crate::grid::DashGrid;
use crate::kinds;
use crate::state::DashState;
use crate::tiles::Tiles;

/// A dashboard: the tiles of `state`, laid out on its grid, in a page that
/// scrolls vertically with `page`, under an overlay scrollbar (it takes no
/// width from the grid).
///
/// It fills the space it is given, tight at its finite maximum, so a
/// sparse dashboard still takes the pointer and the wheel below its last
/// tile. Give it a bounded box: on an unbounded axis (in a column or
/// another scroll) it takes its minimum, usually 0. Each dashboard owns
/// its `state` and its `page`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dashboard<A> {
    /// Where the tiles are.
    pub state: StateId<DashState>,
    /// The page's scroll state.
    pub page: StateId<ScrollState>,
    /// The app's tiles.
    pub tiles: A,
}

impl<A: Tiles> Widget for Dashboard<A> {
    type Body = DashboardBody<A>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::DASHBOARD)
    }

    fn make() -> DashboardBody<A> {
        DashboardBody(PhantomData)
    }
}

/// A [`Dashboard`]'s body: Build names the page and the grid in it;
/// Measure takes the space given and gives it all to the page.
pub struct DashboardBody<A>(PhantomData<fn() -> A>);

impl<A: Tiles> Body for DashboardBody<A> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let dashboard = rd.widget::<Dashboard<A>>();
        let grid = DashGrid {
            state: dashboard.state,
            tiles: dashboard.tiles,
        };
        let mut ui = Ui::with_reader(cx.kids(), rd, dashboard.look);
        ui.build()
            .scroll(dashboard.page)
            .vertical()
            .scrollbar(true)
            .show(|ui| {
                ui.add(grid);
            });
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let size = Size::new(
            fill(c.min.width, c.max.width),
            fill(c.min.height, c.max.height),
        );
        if let Some(page) = cx.first_child() {
            cx.measure(page, Constraints::tight(size));
        }
        size
    }
}

/// An axis's size: its maximum when finite, its minimum otherwise.
const fn fill(min: f32, max: f32) -> f32 {
    if max.is_finite() { max } else { min }
}
