//! Test submodules for the `Button` composite.
//!
//! Split from a 1,762-LOC single tests file. Shared helpers live in
//! `support.rs` and re-export both helpers and the production types as
//! `pub(super)` so cluster files write a single `use super::support::*;`
//! line.

mod support;

mod environment_cache;
mod interaction;
mod interaction_state_machine;
mod layout;
mod sizing_under_constraints;
mod styling;
