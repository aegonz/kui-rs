//! Profiling helpers and entry points.
//!
//! Scopes throughout KUI are emitted through the [`profiling`] facade. Without
//! `profile-with-puffin`, every scope macro expands to no runtime code. With
//! `profile-with-puffin`, CPU scopes feed Puffin's in-process sink; call
//! [`start_puffin_server`] once at application startup and connect
//! `puffin_viewer`.
//!
//! KUI calls `profiling::finish_frame!()` at the end of every rendered frame so
//! Puffin frame markers align with the UI frame loop. GPU timer-query profiling
//! is intentionally not part of this feature.
//!
//! Log output is the application's concern: install a `tracing` subscriber
//! (e.g. `tracing_subscriber::fmt`) from the binary, not the framework.

/// Start a puffin_http server bound to `127.0.0.1:8585`.
///
/// Connect with `puffin_viewer --url 127.0.0.1:8585` to view live profiling
/// data. The server is leaked into a static so it lives for the rest of the
/// process; intended to be called exactly once at app startup.
///
/// Without the `profile-with-puffin` feature this is a no-op that returns
/// `Ok(())` immediately, so call sites do not need to be feature-gated.
///
/// # Errors
///
/// Returns the underlying `std::io::Error` if the TCP listener bind fails.
#[cfg(feature = "profile-with-puffin")]
pub fn start_puffin_server() -> std::io::Result<()> {
    let server = puffin_http::Server::new("127.0.0.1:8585")
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    puffin::set_scopes_on(true);
    std::mem::forget(server);
    Ok(())
}

/// Start a puffin_http server (no-op without `profile-with-puffin`).
///
/// # Errors
///
/// Never errors when the feature is disabled.
#[cfg(not(feature = "profile-with-puffin"))]
pub fn start_puffin_server() -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_puffin_server_has_stable_signature() {
        // Type-check the public entry point without binding a real port,
        // leaking a server, or globally enabling Puffin for unrelated tests.
        // Enabling scopes intentionally adds profiler allocations, so doing
        // that here made allocation guards order-dependent under all-features.
        let _start: fn() -> std::io::Result<()> = start_puffin_server;
    }
}
