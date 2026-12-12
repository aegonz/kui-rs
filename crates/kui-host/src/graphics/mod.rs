//! The window's Metal layer, its swapchain surface and the per-frame GPU
//! completion ring (each frame's GPU end, from its own command buffers or
//! a sentinel).

#[doc(hidden)]
pub mod gpu_completion;
#[cfg(test)]
mod gpu_wait;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod metal_layer;
#[doc(hidden)]
pub mod prewarm;
pub mod surface;

/// The lock every kui-host test that opens a Metal device holds for its
/// whole run (F-255), so that one test's device, submits and polling never
/// land inside another's GPU timings: the gpu-completion ring's and the
/// surface's tests, and the Metal layer's tests that make a device. Tests
/// that open no device (a bare layer's properties, a ring without a queue)
/// run beside them. A test that panics poisons it; the next one takes it
/// anyway (`unwrap_or_else(PoisonError::into_inner)`). The lock is per
/// process: GPU work in another process (a second session's tests, a
/// window run, a runner that starts one process per test) still runs
/// beside these tests, so a control that reads off its rail in a `cargo
/// test` next to other GPU work may be that work, not a test the lock
/// missed.
#[cfg(all(test, target_os = "macos"))]
pub(crate) static METAL_DEVICE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub use gpu_completion::{
    FrameGpuCost, GpuCostSample, GpuDone, GpuEndDropped, GpuEndSource, GpuLateStarts,
    LATE_START_OVER,
};
pub use surface::{
    Configure, DeviceAccess, DrawablePresented, FRAME_LATENCY, Presentation, Submit, SurfaceError,
    SurfaceFrame, SurfaceOptions, WindowSurface,
};
