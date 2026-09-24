//! In-app toast rendering backend.
//!
//! Renders toasts inside the host application's window via the KUI
//! component tree. Used as the default fallback when an OS backend is
//! unavailable, and as the explicit choice for apps that want full visual
//! control.
//!
//! Only available with the `in-app` cargo feature (default).

// Implementation lives in submodules and gets wired up by the
// `kui-notifications` integration commit that follows the standalone-core
// scaffolding. Right now this module is intentionally empty so the rest of
// the crate compiles with the default feature set.
