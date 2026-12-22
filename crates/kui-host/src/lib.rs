//! KUI's window host: the parts of the window, input and frame-timing
//! machinery that name nothing of a UI core.
//!
//! - [`input`]: the input vocabulary a window delivers (keys, buttons,
//!   scroll deltas, cursor styles and the input, pointer-signal and
//!   pointer-gesture events with their timestamps).
//! - [`window`]: window identity, its display, its presentation, the
//!   system's chrome over a full-screen window and the OS color scheme.
//! - [`app`]: the window's frame loop and the OS services around it
//!   (clipboard, host calls, event clock, vsync-source selection).
//! - [`graphics`]: the window surface, the Metal layer and the GPU
//!   completion ring.
//! - [`metrics`]: frame-timing records and latency histograms.
//!
//! This crate never depends on a UI core: the core's glue (kui-app) uses
//! it.

#[cfg(test)]
#[global_allocator]
static TEST_ALLOCATOR: alloc_counter::CountingAllocator = alloc_counter::CountingAllocator;

/// The counting allocator this crate's allocation tests read.
#[cfg(test)]
mod alloc_counter;
pub mod app;
pub mod event;
#[cfg(target_os = "macos")]
mod file_url;
pub mod graphics;
pub mod input;
pub mod metrics;
#[cfg(target_os = "macos")]
mod ns_string;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod window;

/// Whether `kui-host` was built with its test-only `testing` feature.
pub const TESTING_ENABLED: bool = cfg!(feature = "testing");
