//! Extension trait that adds `with_toast_center` to `kui::App`.
//!
//! `kui` deliberately does not know about `ToastCenter` (per the cycle
//! resolution in the redesign plan: `kui-notifications` depends on `kui`,
//! never the other way round). This trait is the small ergonomic shim that
//! lets app authors write
//!
//! ```ignore
//! use kui::App;
//! use kui_notifications::{AppExt, ToastCenter};
//!
//! App::new()
//!     .with_toast_center(|handle| {
//!         ToastCenter::with_backend(handle.clone(), my_backend())
//!     })
//!     .window_scene(/* ... */)
//!     .open_initial_window(/* ... */)
//!     .run();
//! ```
//!
//! Internally it just forwards to [`kui::App::env_with_runtime`], which is
//! the generic mechanism in `kui` for installing tokio-aware services.

use kui::App;

use crate::ToastCenter;

/// Adds toast-specific helpers to [`kui::App`].
pub trait AppExt: Sized {
    /// Construct a [`ToastCenter`] from the running tokio runtime and inject
    /// it into every new window's environment. Inside views, retrieve it
    /// with `ctx.env::<ToastCenter>()`.
    #[must_use]
    fn with_toast_center<F>(self, factory: F) -> Self
    where
        F: FnOnce(&tokio::runtime::Handle) -> ToastCenter + Send + 'static;

    /// Install an already-built [`ToastCenter`] into every window's
    /// environment. Use this only when you have an `Arc`-clonable handle
    /// constructed elsewhere — the runtime-aware [`Self::with_toast_center`]
    /// is normally what you want.
    #[must_use]
    fn with_toast_center_value(self, center: ToastCenter) -> Self;
}

impl AppExt for App {
    fn with_toast_center<F>(self, factory: F) -> Self
    where
        F: FnOnce(&tokio::runtime::Handle) -> ToastCenter + Send + 'static,
    {
        self.env_with_runtime(factory)
    }

    fn with_toast_center_value(self, center: ToastCenter) -> Self {
        self.env(center)
    }
}
