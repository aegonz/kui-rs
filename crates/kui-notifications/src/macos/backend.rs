//! `MacOsBackend` — implements [`ToastBackend`] against `UNUserNotifications`.
//!
//! **Status (Phase A):** architecture, registry, delegate routing, request-id
//! codec, bundle detection and dispatcher state machine are all in place and
//! testable. `MacOsBackend::probe` runs the bundle check and is wired up so
//! [`super::super::select::BackendStrategy::Auto`] can fall back to the in-app
//! renderer cleanly. The actual `UNUserNotificationCenter` calls are the
//! follow-up commit that lands once the [`super::sys`] FFI module is filled
//! in. Until then `present` returns a synthetic [`crate::backend::BackendFault::Unavailable`]
//! event so the center observes a clean failure path rather than silent
//! delivery loss.

use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::backend::{
    BackendCapabilities, BackendEvent, BackendFault, BackendKind, BoxFuture, Platform,
    PreparedToast, PresentContext, ToastBackend,
};
use crate::id::ToastId;
use crate::permission::{BackendInitError, PermissionStatus, UnsupportedReason};

/// macOS-backed implementation of [`ToastBackend`].
pub struct MacOsBackend {
    permission_cache: Arc<Mutex<PermissionStatus>>,
}

impl MacOsBackend {
    /// Construct a backend or fail with a reason the auto-selector can act on.
    ///
    /// `runtime` is reserved for the FFI follow-up which spawns the
    /// dispatcher actor on it.
    ///
    /// # Errors
    ///
    /// Returns [`BackendInitError::Unavailable`] when the host process is not
    /// running inside an `.app` bundle (UserNotifications silently rejects
    /// such processes).
    pub fn new(_runtime: &tokio::runtime::Handle) -> Result<Self, BackendInitError> {
        Self::probe()?;
        Ok(Self {
            permission_cache: Arc::new(Mutex::new(PermissionStatus::NotDetermined)),
        })
    }

    /// Returns `Ok(())` if the host process can plausibly use the macOS
    /// notification service.
    ///
    /// Mirrors the Apple bundle requirement check; safe to call from any
    /// thread. Wired up by [`super::bundle::classify`] and the runtime
    /// `NSBundle` lookups in [`super::sys`] (the latter still TODO — see
    /// module docs).
    pub fn probe() -> Result<(), BackendInitError> {
        // NOTE: real implementation will sniff `Bundle.mainBundle` via objc2
        // and call `super::bundle::classify` with the values. Until the FFI
        // lands, treat the backend as unavailable so the auto-selector
        // routes to the in-app fallback.
        Err(BackendInitError::Unavailable(
            UnsupportedReason::NotYetImplemented,
        ))
    }

    fn report_unavailable(events_tx: &mpsc::Sender<BackendEvent>, id: ToastId) {
        let fault = BackendFault::Rejected {
            id,
            reason: "macOS backend FFI not yet wired up; see kui_notifications::macos::sys".into(),
        };
        let _ = events_tx.try_send(BackendEvent::Fault(fault));
    }
}

impl ToastBackend for MacOsBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::full(BackendKind::Os(Platform::MacOs))
    }

    fn present(&self, ctx: PresentContext, prepared: PreparedToast) {
        // Phase A: surface a clean Fault until the FFI lands.
        Self::report_unavailable(&ctx.events_tx, prepared.id);
    }

    fn dismiss(&self, _id: ToastId) {}
    fn dismiss_all(&self) {}

    fn request_permission(&self) -> BoxFuture<'static, PermissionStatus> {
        let cache = self.permission_cache.clone();
        Box::pin(async move {
            *cache.lock() = PermissionStatus::Unsupported;
            PermissionStatus::Unsupported
        })
    }

    fn permission_status(&self) -> BoxFuture<'static, PermissionStatus> {
        let cache = self.permission_cache.clone();
        Box::pin(async move { *cache.lock() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle() -> tokio::runtime::Handle {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .handle()
            .clone()
    }

    #[test]
    fn probe_reports_not_yet_implemented_until_ffi_lands() {
        let result = MacOsBackend::probe();
        assert!(matches!(
            result,
            Err(BackendInitError::Unavailable(
                UnsupportedReason::NotYetImplemented
            )),
        ));
    }

    #[test]
    fn new_propagates_probe_error() {
        let h = handle();
        let result = MacOsBackend::new(&h);
        assert!(result.is_err());
    }

    #[test]
    fn capabilities_reports_macos_kind() {
        // Bypass `new` so the test runs even though the FFI is stubbed.
        let backend = MacOsBackend {
            permission_cache: Arc::new(Mutex::new(PermissionStatus::NotDetermined)),
        };
        assert_eq!(
            backend.capabilities().kind,
            BackendKind::Os(Platform::MacOs),
        );
    }
}
