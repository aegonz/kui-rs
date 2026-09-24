//! Backend selection strategy.

use crate::backend::ToastBackend;

/// How the [`ToastCenter`](crate::ToastCenter) should pick a backend at
/// construction time.
pub enum BackendStrategy {
    /// Try the OS backend; fall back to in-app if unavailable.
    Auto,
    /// Use the OS backend or fail.
    OsOnly,
    /// Use the in-app backend exclusively.
    InAppOnly,
    /// Use a caller-provided backend.
    Custom(Box<dyn ToastBackend>),
}

impl std::fmt::Debug for BackendStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => f.write_str("Auto"),
            Self::OsOnly => f.write_str("OsOnly"),
            Self::InAppOnly => f.write_str("InAppOnly"),
            Self::Custom(_) => f.write_str("Custom(<dyn ToastBackend>)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        BackendCapabilities, BackendKind, BoxFuture, PreparedToast, PresentContext, ToastBackend,
    };
    use crate::id::ToastId;
    use crate::permission::PermissionStatus;

    struct Noop;
    impl ToastBackend for Noop {
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities::full(BackendKind::Test)
        }
        fn present(&self, _ctx: PresentContext, _prepared: PreparedToast) {}
        fn dismiss(&self, _id: ToastId) {}
        fn dismiss_all(&self) {}
        fn request_permission(&self) -> BoxFuture<'static, PermissionStatus> {
            Box::pin(async { PermissionStatus::Granted })
        }
        fn permission_status(&self) -> BoxFuture<'static, PermissionStatus> {
            Box::pin(async { PermissionStatus::Granted })
        }
    }

    #[test]
    fn debug_formatting() {
        assert_eq!(format!("{:?}", BackendStrategy::Auto), "Auto");
        assert_eq!(format!("{:?}", BackendStrategy::OsOnly), "OsOnly");
        assert_eq!(format!("{:?}", BackendStrategy::InAppOnly), "InAppOnly");
        let custom = BackendStrategy::Custom(Box::new(Noop));
        assert_eq!(format!("{custom:?}"), "Custom(<dyn ToastBackend>)");
    }
}
