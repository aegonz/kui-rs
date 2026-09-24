//! End-to-end cursor pipeline tests.
//!
//! `cursor_style_at` on an isolated element is not enough: the original bug
//! was that the host's cursor-resolution path never queried the element when
//! it lived inside an overlay, so the OS cursor stayed `Default`. These tests
//! drive `ViewContainer::handle_input(MouseMoved)` end-to-end and assert the
//! resolved style on `InteractionState::current_cursor()` — the same value
//! that the window task hands to `winit`.
//!
//! Split from a 1,373-LOC single file into one submodule per behavior
//! cluster. Helpers live in `support.rs` and are re-exported as
//! `pub(super)` so each cluster file's only `use` line is
//! `use super::support::*;`.

mod support;

mod button_widget_cursors;
mod clock_tick_hover_flicker;
mod hover_move_allocations;
mod hover_path;
mod hover_swap_stress;
mod hover_topmost_hit_invariant;
mod keyboard_dispatch_allocations;
mod modal_and_pointer_lost;
mod resolution;
mod stationary_hover_after_rebuild;
mod window_focus_and_misc;
