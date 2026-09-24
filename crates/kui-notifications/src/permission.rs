//! Backend permission and availability state.

use thiserror::Error;

/// Authorization state for a backend that requires user consent.
///
/// In-app and other always-on backends report [`PermissionStatus::Granted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionStatus {
    /// User has not yet been asked. Calling
    /// [`ToastCenter::request_permission`](crate::ToastCenter::request_permission)
    /// will trigger a system prompt.
    NotDetermined,
    /// User has authorized notifications.
    Granted,
    /// User has explicitly denied notifications.
    Denied,
    /// Backend has no concept of permissions (in-app, stub).
    Unsupported,
}

/// Why a particular backend cannot run on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsupportedReason {
    /// Process is not running inside an `.app` bundle. macOS-only.
    UnbundledRustBinary,
    /// `NSBundle.mainBundle.bundleIdentifier` returned `nil` or empty.
    NoBundleId,
    /// Backend is compiled but not yet implemented for this platform.
    NotYetImplemented,
    /// Some other backend-specific reason.
    Other(String),
}

impl std::fmt::Display for UnsupportedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnbundledRustBinary => f.write_str("running outside an .app bundle"),
            Self::NoBundleId => f.write_str("missing or empty bundle identifier"),
            Self::NotYetImplemented => f.write_str("backend not yet implemented"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

/// Errors raised when constructing a backend.
#[derive(Debug, Error)]
pub enum BackendInitError {
    /// Backend is not supported in this environment.
    #[error("backend unavailable: {0}")]
    Unavailable(UnsupportedReason),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_reason_display() {
        assert_eq!(
            UnsupportedReason::UnbundledRustBinary.to_string(),
            "running outside an .app bundle",
        );
        assert_eq!(
            UnsupportedReason::NoBundleId.to_string(),
            "missing or empty bundle identifier",
        );
        assert_eq!(
            UnsupportedReason::NotYetImplemented.to_string(),
            "backend not yet implemented",
        );
        assert_eq!(
            UnsupportedReason::Other("custom".into()).to_string(),
            "custom",
        );
    }

    #[test]
    fn init_error_wraps_reason() {
        let err = BackendInitError::Unavailable(UnsupportedReason::NoBundleId);
        let msg = err.to_string();
        assert!(msg.contains("backend unavailable"));
        assert!(msg.contains("missing or empty bundle identifier"));
    }

    #[test]
    fn permission_status_eq() {
        assert_eq!(PermissionStatus::Granted, PermissionStatus::Granted);
        assert_ne!(PermissionStatus::Granted, PermissionStatus::Denied);
    }
}
