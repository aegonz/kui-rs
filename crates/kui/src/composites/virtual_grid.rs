//! Virtualized 2D grid primitives.
//!
//! [`AxisExtents`] maps cell indices to pixel offsets for one axis (rows or
//! columns), supporting uniform, sparse estimated, and source-backed sizing
//! without storage proportional to the logical count. [`VirtualGrid`] holds two of them — one per axis —
//! to virtualize a 2D grid of freeform cells: only cells inside the visible
//! window (plus a cache margin) are realized, mounted, laid out, and rendered.

mod change;
mod diagnostics;
mod element;
mod extent;
mod identity;
mod logical;
mod radix_extent;
mod window;

pub use change::{GridChangeSet, GridContentUpdate};
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
pub use diagnostics::GridDiagnosticsSnapshot;
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
pub use element::RealizedGridCellSnapshot;
pub use element::{
    CellBuilder, CellVicinity, GridViewportState, PreparedAxisViewport, PreparedGridAxisAdoption,
    PreparedGridViewport, RevealAlignment, RowMeasurementOwnership, VirtualGrid,
    VirtualGridElement,
};
pub use extent::{
    AxisExtentBlock, AxisExtentProvider, AxisExtentSnapshot, AxisExtents, AxisMeasurement,
    AxisMetricUpdate,
};
pub use identity::{GridCell, GridCellIdentity, GridIdentityError, GridIdentityKey};
pub use logical::{
    AxisGeometryError, AxisPosition, AxisRange, CellRange, GridPosition, TableIndex,
};
pub use window::{
    AxisWindow, AxisWindowPrediction, AxisWindowRequest, GridWindow, GridWindowPrediction,
    RealizationBudget, calculate_axis_window, calculate_grid_window,
};
