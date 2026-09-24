//! Extension trait that adds dashboard helpers to [`kui::App`].
//!
//! `kui` deliberately does not know about the widget registry, message bus,
//! or dashboard theme — they live in this crate. This trait is the small
//! ergonomic shim that lets app authors inject those resources into the
//! environment via the standard [`kui::App::env`] hook:
//!
//! ```ignore
//! use kui::App;
//! use kui_dashboard::{DashboardAppExt, WidgetRegistry, MessageBus};
//! use std::sync::Arc;
//!
//! App::new()
//!     .with_widget_registry(WidgetRegistry::new())
//!     .with_message_bus(MessageBus::new())
//!     .with_dashboard_theme(Arc::new(MyTheme))
//!     .window_scene(/* ... */)
//!     .open_initial_window(/* ... */)
//!     .run();
//! ```

use std::sync::Arc;

use kui::App;

use crate::theme::DashboardTheme;
use crate::widget::{MessageBus, WidgetRegistry};

/// Adds dashboard-specific helpers to [`kui::App`].
///
/// Each method forwards to [`App::env`], which inserts the value into every
/// new window's environment. Inside views, retrieve the registered values
/// via `ctx.environment().get::<T>()` or — for the theme — via
/// [`EnvironmentExt::dashboard_theme`](crate::theme::EnvironmentExt::dashboard_theme).
pub trait DashboardAppExt: Sized {
    /// Inject a [`WidgetRegistry`] into the environment.
    #[must_use]
    fn with_widget_registry(self, registry: WidgetRegistry) -> Self;

    /// Inject a [`MessageBus`] into the environment.
    #[must_use]
    fn with_message_bus(self, bus: MessageBus) -> Self;

    /// Inject a [`DashboardTheme`] into the environment as
    /// `Arc<dyn DashboardTheme>`, mirroring how `kui` stores
    /// `Arc<dyn KuiControlTheme>`.
    #[must_use]
    fn with_dashboard_theme(self, theme: Arc<dyn DashboardTheme>) -> Self;
}

impl DashboardAppExt for App {
    fn with_widget_registry(self, registry: WidgetRegistry) -> Self {
        self.env(registry)
    }

    fn with_message_bus(self, bus: MessageBus) -> Self {
        self.env(bus)
    }

    fn with_dashboard_theme(self, theme: Arc<dyn DashboardTheme>) -> Self {
        self.env(theme)
    }
}
