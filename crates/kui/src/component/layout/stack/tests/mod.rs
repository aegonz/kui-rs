//! Test submodules for stack layout (`VStack` / `HStack` / `ZStack`).
//!
//! Split from a 1,228-LOC single `tests.rs`. Tests are clustered by
//! layout phase / behavior (basic measure + place, flex distribution,
//! layout cache, cross-axis fill, overflow policy, `FlexItemStyle`
//! grow/shrink). Shared fixtures live in `support.rs` and are
//! re-exported as `pub(super)` so each cluster file's only `use` line
//! is `use super::support::*;`. No test was modified or removed.

mod support;

mod basic;
mod cache;
mod cross_fill;
mod flex_item;
mod flex_layout;
mod overflow;
