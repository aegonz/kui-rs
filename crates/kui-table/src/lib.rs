//! Reactive painted table widget for KUI apps.
//!
//! - **App-owned rows:** each row `R` lives in its own `Local<R>` cell in the
//!   window state that the app's ingest applies own; [`Table`] never writes a
//!   row.
//! - **Table-owned looks and scroll:** [`TableState`] sits inside that same
//!   window state (slots, looks, cursor, and nested [`kui_widgets::ScrollState`]),
//!   so ingest applies, reducers, and input handlers call the same writers.
//! - **Fixed columns and pooled slots:** one [`SlotRowBody`] node per mounted
//!   slot (`<= 1,024`). A live tick repaints strictly the changed live slots
//!   with zero Build, Measure, Place, Props, or heap allocations (a
//!   [`Cell::Text`] string the window has not shaped before is the one
//!   exception: it shapes, once, in the Paint that first draws it).
//! - **Row actions:** every live row draws its action keys' labels as flat
//!   ink; the keys' recipes are drawn on the hovered row only, never on the
//!   selected one, so a tick of the selected row repaints no recipe.
//! - **Mount about as many slots as can be seen:** a mounted slot repaints
//!   on its row's ticks whether it is in view or not, until the virtual list
//!   and virtual table mount only the rows in view.

#![forbid(unsafe_code)]
#![deny(clippy::must_use_candidate)]

// The table's tick, shared by the timing check's `table/` frames
// (kui-render-bench) and the perfcheck bench. Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod ab;
mod state;
mod table;
mod tokens;
mod tracks;

/// Node kinds reserved for `kui-table` (`48..=63`), alongside `kui-widgets`
/// (`0..=31`) and `kui-dashboard` (`32..=47`).
pub(crate) mod kinds {
    use kui_core::node::NodeKind;

    pub(crate) const TABLE: NodeKind = NodeKind::new(48);
    pub(crate) const HEAD: NodeKind = NodeKind::new(49);
    pub(crate) const ROWS: NodeKind = NodeKind::new(50);
    pub(crate) const SLOT_ROW: NodeKind = NodeKind::new(51);
    pub(crate) const HOVER: NodeKind = NodeKind::new(52);
    pub(crate) const SELECTION: NodeKind = NodeKind::new(53);
}

pub use kui_widgets::Tone;
pub use state::{
    By, Cell, CellFn, Col, Cursor, InkFn, Level, MAX_SLOTS, NO_KEY, Nav, NavKeys, NavOutcome,
    Picked, Pivot, PivotSide, RowAct, RowAction, RowHit, RowInk, RowKey, Shown, Slot, SlotLook,
    Source, TableAction, TableState,
};
#[cfg(any(test, feature = "testing"))]
pub use table::{HoverBody, SelectionBody};
pub use table::{RowsBody, SlotRowBody, Table, TableBody, TableHeadBody};
