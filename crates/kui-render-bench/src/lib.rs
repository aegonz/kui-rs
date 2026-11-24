//! Fixed scenes, timing and allocation counts for KUI's renderer.
//!
//! Everything runs headless, into a retained texture: no surface and no
//! window. The one exception is first light's demo binary
//! (`kui-first-light`, feature `first-light`), which opens a window.
//!
//! - [`counters`]: the allocation counts by the renderer's regions
//!   (`kui-counters`' counting allocator).
//! - [`scenes`]: the fixed scenes and the deltas that drive them.
//! - [`acceptance`]: the renderer's acceptance run over the quad scenes.
//! - [`ab`]: the paired timing check's driver and the renderer's workloads
//!   it compares (`kui-render-bench ab`; kui-ab shares the driver).
//! - [`first_light`]: the demo window's flags, scene and frame records.
//! - [`harness`], [`measure`], [`report`], [`cli`]: the timing harness, its
//!   pacing, GPU timing and clock labels, its reports and its command line.
//! - [`wake`]: the wake-cost study's arms on the harness's paced run.
//! - [`gpu_wait`]: the GPU tests' waits for their own submissions, and the
//!   `KUI_GPU_CONTROLS` variable they and the harness's GPU controls read.
#![deny(unsafe_code)]

pub mod ab;
pub mod acceptance;
pub mod cli;
pub mod counters;
pub mod first_light;
pub mod gpu;
pub mod gpu_wait;
// `getloadavg` and the user-interactive QoS call, each with its safety
// argument.
#[allow(unsafe_code)]
pub mod harness;
pub mod json;
// The hal-mapped timestamp read and the Metal sentinel command buffers,
// each with its safety argument.
#[allow(unsafe_code)]
pub mod measure;
pub mod noadapter;
pub mod preflight;
pub mod recorded;
pub mod report;
pub mod scenes;
// Its submodules relax `unsafe_code` one by one, each block with its
// safety argument.
pub mod wake;
