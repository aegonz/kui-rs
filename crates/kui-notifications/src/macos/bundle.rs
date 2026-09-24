//! Detect whether the host process is running inside an `.app` bundle.
//!
//! `UNUserNotificationCenter` silently rejects notifications from unbundled
//! binaries (no `bundleIdentifier`). We sniff for the bundle once at backend
//! construction so the auto-selector can fall back to the in-app renderer
//! before any toast gets quietly swallowed.
//!
//! The actual `NSBundle` calls live in [`sys`](super::sys); the pure logic
//! that decides "is this bundled" lives here so it can be unit-tested
//! cross-platform with injected fixture values.

use crate::permission::UnsupportedReason;

/// Decide whether the given `NSBundle.mainBundle` snapshot indicates a
/// proper `.app` bundle.
///
/// `bundle_id` is `Bundle.mainBundle.bundleIdentifier` (Apple returns `nil`
/// for unbundled processes — represented here as `None`). `bundle_path` is
/// `Bundle.mainBundle.bundlePath`.
///
/// Returns `Ok(())` for properly bundled apps, `Err(reason)` otherwise.
pub fn classify(bundle_id: Option<&str>, bundle_path: &str) -> Result<(), UnsupportedReason> {
    let Some(id) = bundle_id else {
        return Err(UnsupportedReason::NoBundleId);
    };
    if id.is_empty() {
        return Err(UnsupportedReason::NoBundleId);
    }
    if !path_is_inside_app_bundle(bundle_path) {
        return Err(UnsupportedReason::UnbundledRustBinary);
    }
    Ok(())
}

/// Whether `path` looks like a binary inside an `.app` bundle.
///
/// macOS `.app` directories are always lowercase, but clippy still nudges
/// toward the explicit `Path::extension` check.
fn path_is_inside_app_bundle(path: &str) -> bool {
    use std::path::Path;
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        || path.contains(".app/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_bundle_id_is_rejected() {
        assert_eq!(
            classify(None, "/Applications/Foo.app"),
            Err(UnsupportedReason::NoBundleId),
        );
    }

    #[test]
    fn empty_bundle_id_is_rejected() {
        assert_eq!(
            classify(Some(""), "/Applications/Foo.app"),
            Err(UnsupportedReason::NoBundleId),
        );
    }

    #[test]
    fn unbundled_binary_is_rejected() {
        assert_eq!(
            classify(Some("com.example.cli"), "/Users/me/target/debug/cli"),
            Err(UnsupportedReason::UnbundledRustBinary),
        );
    }

    #[test]
    fn proper_app_bundle_is_accepted() {
        assert!(classify(Some("com.example.app"), "/Applications/Foo.app").is_ok());
    }

    #[test]
    fn nested_app_bundle_is_accepted() {
        assert!(
            classify(
                Some("com.example.app"),
                "/Applications/Foo.app/Contents/Helpers/Bar"
            )
            .is_ok()
        );
    }
}
