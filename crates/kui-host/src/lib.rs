//! KUI's window host: the parts of the window, input and frame-timing
//! machinery that name nothing of a UI core.
//!
//! - [`input`]: the input vocabulary a window delivers (keys, buttons,
//!   scroll deltas, cursor styles and the input, pointer-signal and
//!   pointer-gesture events with their timestamps).
//! - [`window`]: window identity, the scene id and the OS color scheme.
//! - [`app`]: OS services the app thread calls (clipboard, event clock,
//!   vsync-source selection, window activity).
//! - [`graphics`]: the Metal layer and the GPU completion sentinels.
//! - [`metrics`]: frame-timing records, histograms and the startup
//!   timeline.
//! - [`alloc_counter`]: the counting allocator the allocation gates read.
//!
//! This crate never depends on `kui`: `kui` re-exports what it uses from
//! here.

#[cfg(test)]
#[global_allocator]
static TEST_ALLOCATOR: alloc_counter::SystemCountingAllocator =
    alloc_counter::SystemCountingAllocator::system();

pub mod alloc_counter;
pub mod app;
#[cfg(feature = "devtools")]
pub mod devtools;
pub mod event;
pub mod graphics;
pub mod input;
pub mod metrics;
#[doc(hidden)]
pub mod platform;
pub mod window;
