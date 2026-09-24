//! [`ToastBackend`] trait and the events backends communicate through.
//!
//! A backend is the thing that actually shows a toast — either an OS
//! notification service (macOS UserNotifications today) or the in-app overlay
//! renderer. The backend trait is intentionally narrow: backends do not own
//! the user-facing API surface, just `present` / `dismiss` plus the channel
//! they push lifecycle events back through.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use thiserror::Error;
use tokio::sync::mpsc;

use crate::id::ToastId;
use crate::permission::PermissionStatus;
use crate::toast::{
    ActionId, DismissReason, ToastAction, ToastDuration, ToastIcon, ToastPosition, ToastSeverity,
};

/// Convenience alias for `dyn`-friendly async trait methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Snapshot of a [`Toast`](crate::Toast) handed to a backend.
///
/// Immutable, `Arc`-shared so backends can keep a reference cheaply.
#[derive(Debug, Clone)]
pub struct PreparedToast {
    /// Center-assigned id.
    pub id: ToastId,
    /// Title.
    pub title: String,
    /// Optional body.
    pub body: Option<String>,
    /// Optional icon.
    pub icon: Option<ToastIcon>,
    /// Severity.
    pub severity: ToastSeverity,
    /// Duration policy.
    pub duration: ToastDuration,
    /// Position hint (in-app only).
    pub position_hint: Option<ToastPosition>,
    /// Actions, capped at [`MAX_TOAST_ACTIONS`](crate::toast::MAX_TOAST_ACTIONS).
    pub actions: Arc<[ToastAction]>,
    /// Optional group / replacement key.
    pub group_id: Option<String>,
}

impl PreparedToast {
    /// Look up an action by id.
    #[must_use]
    pub fn action(&self, id: &ActionId) -> Option<&ToastAction> {
        self.actions.iter().find(|a| &a.id == id)
    }
}

/// Per-call context passed to a backend's `present`.
pub struct PresentContext {
    /// Channel the backend uses to report lifecycle events back to the center.
    /// Must always be writable from any thread (use `try_send` from system
    /// callback threads to avoid blocking).
    pub events_tx: mpsc::Sender<BackendEvent>,
    /// Tokio handle for spawning helper tasks.
    pub runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for PresentContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PresentContext").finish()
    }
}

/// Lifecycle signal a backend pushes back to the center.
#[derive(Debug, Clone)]
pub enum BackendEvent {
    /// Backend confirmed the toast is now visible.
    Presented(ToastId),
    /// Toast is no longer visible.
    Dismissed(ToastId, DismissReason),
    /// Backend's permission state changed.
    PermissionChanged(PermissionStatus),
    /// Backend hit an unrecoverable problem.
    Fault(BackendFault),
}

/// Backend-level error.
#[derive(Debug, Clone, Error)]
pub enum BackendFault {
    /// Backend went away (daemon unreachable, etc.). Subsequent presents
    /// should be re-routed to the fallback.
    #[error("backend unavailable: {0}")]
    Unavailable(String),
    /// Backend rejected this specific toast.
    #[error("toast rejected (id {id}): {reason}")]
    Rejected {
        /// The toast id that was rejected.
        id: ToastId,
        /// Human-readable reason.
        reason: String,
    },
}

/// What kind of backend this is. Lets callers reason about routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// In-app rendering through the host window.
    InApp,
    /// OS notification service.
    Os(Platform),
    /// Backend used in tests.
    Test,
}

/// Operating-system identifier for an OS-routed backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// macOS UserNotifications.
    MacOs,
    /// Windows ToastNotificationManager.
    Windows,
    /// freedesktop.org D-Bus notifications.
    Linux,
}

/// Snapshot of a backend's runtime capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    /// Whether the backend can render action buttons.
    pub supports_actions: bool,
    /// Maximum number of actions per toast.
    pub max_actions: u8,
    /// Whether icons are honored.
    pub supports_icons: bool,
    /// Whether `group_id` triggers replacement / threading.
    pub supports_grouping: bool,
    /// Whether the backend manages its own auto-dismiss timer.
    pub auto_dismiss: bool,
    /// Backend kind.
    pub kind: BackendKind,
}

impl BackendCapabilities {
    /// Sensible defaults for a fully featured backend.
    #[must_use]
    pub const fn full(kind: BackendKind) -> Self {
        Self {
            supports_actions: true,
            max_actions: crate::toast::MAX_TOAST_ACTIONS as u8,
            supports_icons: true,
            supports_grouping: true,
            auto_dismiss: true,
            kind,
        }
    }
}

/// A backend that delivers toasts.
///
/// Implementations must be `Send + Sync + 'static` so the center can keep a
/// `Box<dyn ToastBackend>` and share it across tokio tasks.
///
/// **Threading contract**: all methods may be called from any thread.
/// Implementations must not block the caller — kick work to a dedicated task
/// or queue if needed. Lifecycle events flow back through the
/// [`PresentContext::events_tx`] channel cloned at the first `present` call.
pub trait ToastBackend: Send + Sync + 'static {
    /// Static description of what this backend can do.
    fn capabilities(&self) -> BackendCapabilities;

    /// Display the toast. Must return synchronously.
    fn present(&self, ctx: PresentContext, prepared: PreparedToast);

    /// Dismiss the toast with the given id, if still visible.
    fn dismiss(&self, id: ToastId);

    /// Dismiss every toast this backend currently owns.
    fn dismiss_all(&self);

    /// Trigger an OS permission prompt and resolve to the new status.
    fn request_permission(&self) -> BoxFuture<'static, PermissionStatus>;

    /// Read the current permission state without prompting.
    fn permission_status(&self) -> BoxFuture<'static, PermissionStatus>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toast::ActionId;

    #[test]
    fn capabilities_full_uses_max_actions() {
        let caps = BackendCapabilities::full(BackendKind::InApp);
        assert_eq!(caps.max_actions, crate::toast::MAX_TOAST_ACTIONS as u8);
        assert!(caps.supports_actions);
        assert!(caps.supports_icons);
        assert!(caps.supports_grouping);
        assert!(caps.auto_dismiss);
        assert_eq!(caps.kind, BackendKind::InApp);
    }

    #[test]
    fn prepared_toast_action_lookup() {
        let actions: Arc<[ToastAction]> = Arc::from(vec![
            ToastAction::primary(ActionId::from_static("a"), "A"),
            ToastAction::primary(ActionId::from_static("b"), "B"),
        ]);
        let prepared = PreparedToast {
            id: ToastId::from_raw(1),
            title: "t".into(),
            body: None,
            icon: None,
            severity: ToastSeverity::Info,
            duration: ToastDuration::Default,
            position_hint: None,
            actions,
            group_id: None,
        };

        assert_eq!(
            prepared
                .action(&ActionId::from_static("a"))
                .map(|a| a.id.as_str()),
            Some("a"),
        );
        assert_eq!(
            prepared
                .action(&ActionId::from_static("b"))
                .map(|a| a.id.as_str()),
            Some("b"),
        );
        assert!(prepared.action(&ActionId::from_static("c")).is_none());
    }

    #[test]
    fn backend_fault_display() {
        let f = BackendFault::Unavailable("daemon down".into());
        assert!(f.to_string().contains("daemon down"));
        let r = BackendFault::Rejected {
            id: ToastId::from_raw(7),
            reason: "too long".into(),
        };
        let msg = r.to_string();
        assert!(msg.contains("toast rejected"));
        assert!(msg.contains("7"));
        assert!(msg.contains("too long"));
    }

    #[test]
    fn backend_kind_eq_and_platform() {
        assert_eq!(
            BackendKind::Os(Platform::MacOs),
            BackendKind::Os(Platform::MacOs)
        );
        assert_ne!(
            BackendKind::Os(Platform::MacOs),
            BackendKind::Os(Platform::Windows)
        );
        assert_ne!(BackendKind::InApp, BackendKind::Test);
    }

    #[test]
    fn present_context_debug() {
        let (tx, _rx) = mpsc::channel(1);
        let ctx = PresentContext {
            events_tx: tx,
            runtime: tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .handle()
                .clone(),
        };
        assert!(format!("{ctx:?}").contains("PresentContext"));
    }
}
