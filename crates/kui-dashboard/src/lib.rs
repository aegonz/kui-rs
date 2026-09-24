//! Dashboard widget grid and runtime for the KUI framework.
//!
//! This crate provides:
//!
//! - **[`Grid`]** — a CSS-grid-style layout primitive with fractional/fixed/auto
//!   tracks. Use it like `HStack`/`VStack` for general-purpose 2D arrangement.
//! - **[`GridLayout`]** + **[`GridItem`]** — a cell-coordinate dashboard layout
//!   where children are positioned by `(col, row, width, height)` and gain
//!   drag/resize/close edit-mode chrome.
//! - **[`WidgetRegistry`]**, **[`WidgetFactory`]**, **[`WidgetDescriptor`]**,
//!   **[`MessageBus`]** — runtime infrastructure for dashboard apps that
//!   instantiate widgets dynamically and route inter-widget messages.
//! - **[`DashboardTheme`]** — extension trait theme types implement to provide
//!   `GridItem` styling.
//! - **[`DashboardAppExt`]** — extension trait on [`kui::App`] that injects
//!   the registry, message bus, and theme into the app's environment.
//!
//! # Example
//!
//! ```ignore
//! use kui::App;
//! use kui_dashboard::{DashboardAppExt, WidgetRegistry};
//! use std::sync::Arc;
//!
//! App::new()
//!     .with_widget_registry(WidgetRegistry::new())
//!     .with_dashboard_theme(Arc::new(MyTheme::default()))
//!     .window_scene(/* ... */)
//!     .open_initial_window(/* ... */)
//!     .run();
//! ```

pub mod app_ext;
pub mod cell;
pub mod grid;
pub mod grid_item;
pub mod grid_layout;
pub mod theme;
pub mod widget;

pub use app_ext::DashboardAppExt;
pub use cell::{GridConfig, GridRect};
pub use grid::{
    DynGridCells, Grid, GridCell, GridCellElement, GridElement, GridHitResult, GridPlacement,
    GridTrack, GridTrackSize, ResizeEdge,
};
pub use grid_item::{GridItem, GridItemElement, GridItemStyle, ValidatePositionFn};
pub use grid_layout::{DynChildren, GridLayout, GridLayoutElement, HasGridRect};
pub use theme::{DashboardTheme, EnvironmentExt};
pub use widget::{
    BoxedMessage, MessageBus, WidgetDescriptor, WidgetFactory, WidgetId, WidgetInfo, WidgetRegistry,
};
