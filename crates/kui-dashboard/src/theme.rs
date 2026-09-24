//! Theme extension for dashboard widgets.
//!
//! [`DashboardTheme`] is the addon's parallel to [`kui::KuiControlTheme`].
//! Implement it on the same type that already implements `KuiControlTheme`
//! (or any standalone type) to provide [`GridItem`](crate::GridItem) styling.
//! Inject it into the app environment via
//! [`DashboardAppExt::with_dashboard_theme`](crate::DashboardAppExt::with_dashboard_theme).
//!
//! # Example
//!
//! ```ignore
//! use kui::KuiControlTheme;
//! use kui_dashboard::{DashboardTheme, GridItemStyle};
//!
//! struct MyTheme;
//!
//! impl KuiControlTheme for MyTheme { /* ... */ }
//!
//! impl DashboardTheme for MyTheme {
//!     fn grid_item(&self) -> GridItemStyle {
//!         GridItemStyle::default()
//!     }
//! }
//! ```

use std::sync::Arc;

use kui::environment::Environment;

use crate::grid_item::GridItemStyle;

/// Provides per-widget styling for dashboard items.
///
/// The default impl returns [`GridItemStyle::default()`]; downstream themes
/// override to plug their palette into edit-mode chrome (border, close
/// button, resize handle).
pub trait DashboardTheme: Send + Sync + 'static {
    /// Style for [`GridItem`](crate::GridItem) edit-mode chrome.
    fn grid_item(&self) -> GridItemStyle {
        GridItemStyle::default()
    }
}

/// Convenience accessor on [`kui::Environment`] for the registered
/// [`DashboardTheme`], mirroring [`Environment::control_theme`] for
/// `KuiControlTheme`.
pub trait EnvironmentExt {
    /// Returns the dashboard theme registered in the environment, if any.
    fn dashboard_theme(&self) -> Option<&Arc<dyn DashboardTheme>>;
}

impl EnvironmentExt for Environment {
    fn dashboard_theme(&self) -> Option<&Arc<dyn DashboardTheme>> {
        self.get::<Arc<dyn DashboardTheme>>()
    }
}
