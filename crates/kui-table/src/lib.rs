//! Reactive painted table widget for KUI apps.
//!
//! - **App-owned rows:** each row `R` lives in its own `Local<R>` cell in the
//!   window state that the app's ingest applies own; [`Table`] never writes a
//!   row. Or a data worker orders them ([`Source::fed`], [`FedSource`]): they
//!   live in a row table and show through one app cell a pool slot, which
//!   the table's settle fills.
//! - **Table-owned looks and scroll:** [`TableState`] sits inside that same
//!   window state (the rows in the app's order, slots, looks, cursor, and a
//!   nested [`kui_widgets::list::ListState`]), so ingest applies, reducers,
//!   and input handlers call the same writers. Every row the app passes is
//!   reachable; the scroll position is a row and an offset, never a pixel.
//! - **Fixed columns and a key-addressed slot pool:** one [`SlotRowBody`]
//!   node per mounted slot (`<= 1,024`), mounted once. A key keeps its slot
//!   while its row stays realized, so a re-sort or an insert above moves
//!   slots and repaints only the rows that enter. A live tick repaints strictly the changed live slots
//!   with zero Build, Measure, Place, Props, or heap allocations (a
//!   [`Cell::Text`] string the window has not shaped before is the one
//!   exception: it shapes, once, in the Paint that first draws it).
//! - **Row actions:** every live row draws its action keys' labels as flat
//!   ink; the keys' recipes are drawn on the hovered row only, never on the
//!   selected one, so a tick of the selected row repaints no recipe.
//! - **A pool about as tall as the viewport:** while the rows fit the pool
//!   every one is realized; past it, the rows in view and two rows of
//!   overscan each side are ([`TABLE_WINDOW`]). A realized slot repaints on
//!   its row's ticks whether it is in view or not.

#![forbid(unsafe_code)]
#![deny(clippy::must_use_candidate)]

// The table's tick, shared by the timing check's `table/` frames
// (kui-render-bench) and the perfcheck bench. Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod ab;
mod fed;
mod panes;
mod select;
mod state;
mod table;
mod tokens;
mod tracks;

/// The node kinds kui-table mounts: the table catalog
/// ([`CatalogId::TABLE`]). The list is checked in const: no duplicate, and
/// every kind in the catalog.
///
/// [`CatalogId::TABLE`]: kui_core::node::CatalogId::TABLE
pub(crate) mod kinds {
    use kui_core::node::{CatalogId, NodeKind};
    use kui_types::catalog::{distinct, within};

    /// The table catalog's kind `local`.
    const fn table(local: u8) -> NodeKind {
        NodeKind::of(CatalogId::TABLE, local)
    }

    pub(crate) const TABLE: NodeKind = table(0);
    pub(crate) const HEAD: NodeKind = table(1);
    pub(crate) const ROWS: NodeKind = table(2);
    pub(crate) const SLOT_ROW: NodeKind = table(3);
    pub(crate) const HOVER: NodeKind = table(4);
    pub(crate) const SELECTION: NodeKind = table(5);
    pub(crate) const TOTALS: NodeKind = table(6);
    pub(crate) const XPORT: NodeKind = table(7);
    pub(crate) const MAIN_PANE: NodeKind = table(8);

    /// Every kind kui-table numbers.
    pub(crate) const ALL: &[NodeKind] = &[
        TABLE, HEAD, ROWS, SLOT_ROW, HOVER, SELECTION, TOTALS, XPORT, MAIN_PANE,
    ];
    const _: () = assert!(distinct(ALL), "two table kinds share a number");
    const _: () = assert!(
        within(ALL, CatalogId::TABLE, 0, 0xFF),
        "a table kind is outside the table catalog"
    );
}

pub use fed::{FedParts, FedSource};
/// The data worker's names a table's API takes: [`FedSource::apply`]'s
/// publication message, and the order [`Table::on_sort`] asks for and
/// [`TableState::set_sort`] names, so a table needs no direct dependency
/// on kui-data (or the facade's `data` feature) to use them.
pub use kui_data::{Dir, MAX_TOTALS, PubMsg, SortSpec};
pub use kui_widgets::Tone;
pub use kui_widgets::list::{ListPos, Window};
pub use select::{Selected, Selection};
pub use state::{
    By, Cell, CellFn, Col, Cursor, InkFn, Level, MAX_SLOTS, NO_KEY, Nav, NavKeys, NavOutcome,
    Picked, Pivot, PivotSide, Resized, RowAct, RowAction, RowHit, RowInk, RowKey, RowsChange,
    Shown, Slot, SlotLook, Source, TABLE_WINDOW, TableAction, TableState, TextsFn, Totals,
    TotalsFn,
};
#[cfg(any(test, feature = "testing"))]
pub use table::{HoverBody, SelectionBody};
pub use table::{RowsBody, SlotRowBody, Table, TableBody, TableHeadBody, TotalsBody};
pub use tracks::MAX_COLS;

/// Test-only knobs. Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing {
    pub use crate::fed::{cursor_copies, hold_row, refuse_assign};
}
