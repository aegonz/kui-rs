//! The grid: its tiles, keyed by id in draw order, sized and placed on
//! whole device pixels.

mod body;
mod geom;

use kui_core::node::MountSpec;
use kui_core::phase::StateId;
use kui_widgets::Widget;

use crate::kinds;
use crate::state::DashState;
use crate::tile::Tiles;

pub use body::GridBody;
pub(crate) use body::TileBody;
pub use geom::Geometry;

/// The grid inside a dashboard's page: its props are the state and the
/// app's tiles.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct DashGrid<A> {
    pub(crate) state: StateId<DashState>,
    pub(crate) tiles: A,
}

impl<A: Tiles> Widget for DashGrid<A> {
    type Body = GridBody<A>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::GRID)
    }

    fn make() -> GridBody<A> {
        GridBody::new()
    }
}

/// A tile's node, keyed by its id: the grid sizes and places it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tile;

impl Widget for Tile {
    type Body = TileBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::TILE)
    }

    fn make() -> TileBody {
        TileBody
    }
}
