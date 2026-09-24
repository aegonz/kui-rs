//! Source-first, two-dimensionally virtualized tables for KUI.
//!
//! [`Table`] consumes explicit immutable data and column sources. Logical row
//! and column counts are never materialized by the widget; the generic
//! [`kui::composites::VirtualGrid`] engine realizes only bounded viewport
//! windows.

mod accessibility;
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
mod diagnostics;
mod element;
mod header;
mod header_interaction;
mod layout;
mod pending;
mod selection;
mod source;
mod table;

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
pub mod testing;

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
pub use diagnostics::{TableDiagnosticsSnapshot, TableHarnessDiagnostics};
pub use kui::TableIndex;
pub use selection::*;
pub use source::*;
pub use table::{
    CellActionContext, RowActionContext, RowHeight, StaleCellContext, Table, TableActions,
    TablePlaceholderBuilders, TablePlaceholderContext, TablePlaceholderKind, TableRetryHandle,
    TableStyle,
};

pub use element::TableElement;
