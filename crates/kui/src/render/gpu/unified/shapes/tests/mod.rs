//! Test submodules for `shapes` tessellation.
//!
//! Split from a 1,263-LOC single `tests.rs`. Shared fixtures, SVG
//! constants, and helper functions live in `support.rs` and are
//! re-exported as `pub(super)` so each cluster file's only `use` line
//! is `use super::support::*;`. No test was modified or removed.

mod support;

mod line_aa;
mod paint;
mod path;
mod path_aa;
mod rounded_rect;
mod shadow;
