//! The window's Metal layer, its swapchain surface and the per-frame GPU
//! completion sentinels.

#[doc(hidden)]
pub mod gpu_completion;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod metal_layer;
pub mod surface;

pub use gpu_completion::{FrameGpuCost, GpuCostSample, GpuDone};
pub use surface::{
    Configure, DeviceAccess, DrawablePresented, FRAME_LATENCY, Presentation, Submit, SurfaceError,
    SurfaceFrame, SurfaceOptions, WindowSurface,
};
