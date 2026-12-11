//! Pop-ups drawn in the window, above its content: menus, pop-up lists,
//! popovers, tooltips, sheets and toasts (the pop-up foundation, 1.3).
//!
//! This module lands one PR at a time. Today it holds [`place`], the pure
//! placement beside an anchor (P2p); the overlay core that calls it, its
//! roots, tiers and dismissal come with P2a.

mod place;
#[cfg(all(test, not(loom)))]
mod place_tests;

pub use place::{Place, Side, place};
