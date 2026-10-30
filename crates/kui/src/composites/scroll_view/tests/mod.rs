//! Test submodules for `ScrollView`.
//!
//! Tests were originally a single 2,854-line `tests.rs`. They were split
//! here into one file per behavior cluster, plus the four nested sub-mods
//! the original file already carved out (`scrollbar_animation`, etc.) hoisted
//! to siblings. Helpers shared by every cluster live in `support.rs` and
//! are re-exported as `pub(super)` so each cluster file's only `use` line
//! is `use super::support::*;`. No test was modified or removed.

mod support;

mod animated_and_scrollbar_fade;
mod basic_api;
mod element_methods;
mod horizontal;
mod lifecycle;
mod momentum;
mod precision_deltas;
mod scroll_activity;
mod scrollbar_animation;
mod scrollbar_reconcile;
mod scrollbar_style_plumbing;
mod scrollbar_style_render;
mod sizing;
mod smooth_wheel_and_rubber_band;
mod trackpad;
