//! The measurement core: pass timestamps, pacing, the clock-state probe, the
//! whole-submit bracket and the percentile summary.
//!
//! These modules use only `std`, `wgpu` and, on macOS, `objc2-06` and
//! `objc2-metal-03`, and refer to each other only through `super::`. That is
//! what lets the prototype's timing adapter include this directory by path
//! (`#[path = ".../measure/mod.rs"] mod r8;`) and time its own frames with
//! the same code (renderer-spine ruling 9); the adapter aliases the two
//! objc2 crates under these names.

pub mod bracket;
pub mod clock;
pub mod pace;
pub mod stats;
pub mod timing;
