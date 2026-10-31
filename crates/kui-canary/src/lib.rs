//! KUI v2 replica and canary scenes (RS-01 to RS-08).
//!
//! client-app stays on `v1-frozen` until V6, so the 120 Hz floor is proven on
//! scenes that replicate its workloads (kui-v2-charter §2.1). Each scene runs
//! offscreen through kui-perf-harness (T1), in headless Metal at 3024x1964
//! (T2, feature `gpu-timing`) and in real windows (T3, owner-run).

pub mod census;
pub mod chart;
pub mod chrome;
pub mod dense;
pub mod feed;
pub mod fling;
pub mod gpu;
pub mod icons;
pub mod probe;
pub mod report;
pub mod scene;
pub mod scenes;
pub mod t1;
pub mod t1_cold;
pub mod t3;
pub mod weights;
pub mod workload;
