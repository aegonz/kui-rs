//! Test submodules for `Reconciler`.
//!
//! Split from a 1,525-LOC single tests file. Helpers + tracked-view fakes
//! live in `support.rs` and are re-exported as `pub(super)` so each
//! cluster file's only `use` line is `use super::support::*;`.

mod support;

mod basic_api;
mod dirty_paths_and_reactive;
mod dirty_propagation;
mod lifecycle;
mod paint_axis;
mod tree_version;
mod type_mismatch;
