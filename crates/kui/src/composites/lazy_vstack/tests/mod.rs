//! Test submodules for the `LazyVStack` composite.
//!
//! Split from a single ~1,100-LOC inline tests module into the two
//! suites it had grown: scroll physics (`physics`) and row lifecycle
//! (`lifecycle`). Shared imports live in `support.rs` and are
//! re-exported `pub(super)` so suite files write a single
//! `use super::support::*;` line.

mod support;

mod lifecycle;
mod physics;
