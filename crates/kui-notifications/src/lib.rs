//! Toast and OS notification system for the KUI framework.
//!
//! This crate provides an imperative, thread-safe toast API that can fan out to
//! either an in-app renderer (default) or the host operating system's native
//! notification service (macOS UserNotifications today; Windows / Linux later).
//!
//! The shape mirrors industry-leading native frameworks: a single
//! [`ToastCenter`] handle is constructed once during app startup and injected
//! into the framework's environment. Application code anywhere — async tasks,
//! event handlers, business-logic layers — calls [`ToastCenter::present`] with
//! a [`Toast`] builder. The center forwards the request to a
//! [`ToastBackend`](backend::ToastBackend) and returns a [`ToastHandle`] that
//! can be used to dismiss the toast programmatically.
//!
//! # Example
//!
//! ```ignore
//! use kui_notifications::{Toast, ToastCenter, ToastSeverity, ToastAction, ActionId};
//!
//! let toasts: ToastCenter = /* injected via Environment */;
//!
//! toasts.present(
//!     Toast::success("Saved")
//!         .body("Your changes were saved.")
//!         .action(ToastAction::primary(ActionId::from_static("undo"), "Undo")),
//! );
//! ```

pub mod app_ext;
pub mod backend;
pub mod center;
pub mod handle;
pub mod id;
pub mod permission;
pub mod pump;
pub mod select;
pub mod toast;

#[cfg(feature = "in-app")]
pub mod in_app;

#[cfg(target_os = "macos")]
pub mod macos;

pub use app_ext::AppExt;

pub use backend::{
    BackendCapabilities, BackendEvent, BackendFault, BackendKind, BoxFuture, Platform,
    PreparedToast, PresentContext, ToastBackend,
};
pub use center::ToastCenter;
pub use handle::ToastHandle;
pub use id::ToastId;
pub use permission::{BackendInitError, PermissionStatus, UnsupportedReason};
pub use select::BackendStrategy;
pub use toast::{
    ActionId, DismissReason, SeverityKey, SymbolName, Toast, ToastAction, ToastDuration,
    ToastEvent, ToastIcon, ToastPosition, ToastSeverity,
};
