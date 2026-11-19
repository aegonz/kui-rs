//! Fixed scenes, timing and allocation counts for KUI's renderer.
//!
//! Everything runs headless, into a retained texture: no surface and no
//! window.
//!
//! - [`alloc`]: the counting allocator, split by the renderer's regions.
//! - [`scenes`]: the fixed scenes and the deltas that drive them.
//! - [`acceptance`]: the renderer's acceptance run over the quad scenes.
//! - [`harness`], [`measure`], [`report`], [`cli`]: the timing harness, its
//!   pacing, GPU timing and clock labels, its reports and its command line.
#![deny(unsafe_code)]

pub mod acceptance;
pub mod alloc;
pub mod cli;
pub mod counters;
pub mod gpu;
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
pub mod region;
// The counting allocator.
#[allow(unsafe_code)]
pub mod regions_alloc;
pub mod report;
pub mod scenes;
