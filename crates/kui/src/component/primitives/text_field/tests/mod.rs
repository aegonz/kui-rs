//! Test submodules for the `TextField` component.
//!
//! Tests were originally a single 2,906-line `tests.rs` file. They were
//! split here so each behavior cluster lives in a ~300–600 LOC file and the
//! test author can navigate by feature instead of by line number. The
//! split is mechanical — no test was modified or removed — and every
//! cluster file imports its helpers with `use super::support::*;`, which
//! re-exports both the helpers in `support.rs` and the production
//! `text_field/mod.rs` items.

mod support;

mod building;
mod caret_offsets_and_scroll;
mod focus_and_accessibility;
mod hover_layout_and_change;
mod input_and_keys;
mod pointer;
mod render_and_arrow_keys;
mod selection_and_caret_band;
