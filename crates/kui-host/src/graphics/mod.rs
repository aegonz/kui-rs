//! The window's Metal layer and the per-frame GPU completion sentinels.

#[doc(hidden)]
pub mod gpu_completion;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod metal_layer;

pub use gpu_completion::GpuCostSample;
