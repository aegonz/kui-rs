//! A snap grid of tiles for KUI apps.
//!
//! A [`Dashboard`] is a page `Scroll` that holds one grid of tiles. The
//! app supplies the tiles ([`Tiles`]: what each kind is); the dashboard
//! keeps where they are ([`DashState`]).
//!
//! - **The model is cells.** A tile sits in a [`Rect`] of grid cells. Each
//!   breakpoint of the [`GridSpec`] has its own columns and its own
//!   arrangement, so a width that changes the breakpoint moves no cell.
//! - **The geometry is whole device pixels** ([`Geometry`]). Every column
//!   has one width and the slack goes to the margins, so moving a tile
//!   never resizes it: its subtree keeps its layout, and only its origin
//!   moves.
//! - **The grid's Measure keeps nothing.** It sizes the grid and its tiles
//!   from its constraints; its Place works the geometry out again from
//!   the size it was given and publishes it, so a dry size query above
//!   the dashboard changes nothing.
//! - **Nothing runs while the page scrolls:** the page's scroll is a
//!   property row, which the grid does not read.
//!
//! ```
//! use kui_core::phase::{Config, Phases};
//! use kui_dashboard::{DashState, Dashboard, GridSpec, Sizing, TileAt, TileId, TileKind, Tiles};
//! use kui_widgets::{Component, Root, ScrollState, Ui};
//!
//! /// The app's tiles: one kind, three columns by two rows.
//! #[derive(Clone, Copy, PartialEq)]
//! struct Desk;
//!
//! impl Tiles for Desk {
//!     fn sizing(&self, kind: TileKind) -> Option<Sizing> {
//!         (kind == TileKind(0)).then(|| Sizing::new(3, 2))
//!     }
//!
//!     fn view(&self, _at: TileAt, _ui: &mut Ui<'_>) {}
//! }
//!
//! #[derive(PartialEq)]
//! struct Screen(Dashboard<Desk>);
//!
//! impl Component for Screen {
//!     fn view(&self, ui: &mut Ui<'_>) {
//!         ui.add(self.0);
//!     }
//! }
//!
//! let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
//! let (state, page) = {
//!     let mut lease = unrooted.lease();
//!     let state = DashState::new(&mut lease, GridSpec::DEFAULT);
//!     let id = TileId::new(1).expect("not 0");
//!     DashState::add(&mut lease, state, &Desk, id, TileKind(0), None).expect("room");
//!     (state, lease.insert_state(ScrollState::new))
//! };
//! let tiles = Desk;
//! let _phases = unrooted.root(Root::new(Screen(Dashboard { state, page, tiles })));
//! ```

#![forbid(unsafe_code)]
// As in kui-widgets (ADR-056 F-431): a value built and dropped by mistake
// is a compile error.
#![deny(clippy::must_use_candidate)]

mod dashboard;
mod frame;
mod grid;
mod pack;
mod spec;
mod state;
mod tile;
mod tiles;

/// The node kinds kui-dashboard mounts: the dashboard catalog's locals
/// below `0x80` ([`CatalogId::DASHBOARD`]; kui-widgets' action pad family
/// takes those from `0x80`). The list is checked in const: no duplicate,
/// and every kind in this share.
///
/// [`CatalogId::DASHBOARD`]: kui_core::node::CatalogId::DASHBOARD
pub(crate) mod kinds {
    use kui_core::node::{CatalogId, NodeKind};
    use kui_types::catalog::{distinct, within};

    /// The dashboard catalog's kind `local`.
    const fn dashboard(local: u8) -> NodeKind {
        NodeKind::of(CatalogId::DASHBOARD, local)
    }

    pub(crate) const DASHBOARD: NodeKind = dashboard(0);
    pub(crate) const GRID: NodeKind = dashboard(1);
    pub(crate) const FRAME: NodeKind = dashboard(2);
    pub(crate) const GRIP: NodeKind = dashboard(3);
    pub(crate) const HANDLE: NodeKind = dashboard(4);

    /// Every kind kui-dashboard numbers.
    pub(crate) const ALL: &[NodeKind] = &[DASHBOARD, GRID, FRAME, GRIP, HANDLE];
    const _: () = assert!(distinct(ALL), "two dashboard kinds share a number");
    const _: () = assert!(
        within(ALL, CatalogId::DASHBOARD, 0, 0x7F),
        "a dashboard kind is outside kui-dashboard's share of its catalog"
    );
}

pub use dashboard::{Dashboard, DashboardBody};
pub use frame::{GripBody, HandleBody, TierAxis, Tiers, TileFrameBody, Unit};
pub use grid::{Geometry, GridBody};
pub use spec::{Breakpoint, Breakpoints, Compact, GridSpec};
pub use state::{DEFAULT_CAPACITY, DashError, DashState, Gesture, MAX_CAPACITY, VisibleToken};
pub use tile::{Rect, TileId, TileKind};
pub use tiles::{DragFrom, Handles, Overflow, Sizing, Tier, TileAt, Tiles};
