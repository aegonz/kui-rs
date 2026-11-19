//! Loud failure without a GPU (renderer-spine 3.3).
//!
//! No adapter: exit code 2, a `NO GPU ADAPTER` banner, and no GPU rows.
//! No `TIMESTAMP_QUERY`: exit code 3, CPU rows only, labelled.
//! `KUI_RENDER_NO_GPU_OK=1` turns the no-adapter exit into 0 with the same
//! banner, for environments without a GPU; the floor script on this Mac
//! never sets it. `KUI_RENDER_FORCE_NO_ADAPTER=1` makes the bench find no
//! adapter and `KUI_RENDER_FORCE_NO_TIMESTAMPS=1` makes it ask for no
//! `TIMESTAMP_QUERY`, for the tests of both paths.

/// Lets a missing adapter exit 0 (banner kept).
pub const NO_GPU_OK: &str = "KUI_RENDER_NO_GPU_OK";
/// Makes the bench find no adapter.
pub const FORCE_NO_ADAPTER: &str = "KUI_RENDER_FORCE_NO_ADAPTER";
/// Makes the bench's device lack `TIMESTAMP_QUERY`.
pub const FORCE_NO_TIMESTAMPS: &str = "KUI_RENDER_FORCE_NO_TIMESTAMPS";

pub const EXIT_NO_ADAPTER: u8 = 2;
pub const EXIT_NO_TIMESTAMPS: u8 = 3;
/// The preflight found a locked screen or a busy idle GPU
/// ([`crate::preflight`]).
pub const EXIT_PREFLIGHT_REFUSED: u8 = 4;

/// Whether `name` is set to `1`.
pub fn env_flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// The banner printed when no adapter is found.
pub fn banner(reason: &str) -> String {
    format!("NO GPU ADAPTER: GPU rows not measured ({reason})")
}

/// The exit code for a missing adapter.
pub fn no_adapter_exit_code() -> u8 {
    if env_flag(NO_GPU_OK) {
        0
    } else {
        EXIT_NO_ADAPTER
    }
}

/// The label CPU-only rows carry when the device lacks `TIMESTAMP_QUERY`.
pub const NO_TIMESTAMPS_LABEL: &str = "NO TIMESTAMP_QUERY: GPU rows not measured; CPU rows only";
