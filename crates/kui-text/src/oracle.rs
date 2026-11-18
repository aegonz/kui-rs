//! The shaped-text cache's hooks for the incremental-against-fresh oracle,
//! compiled only under the `incremental-oracle` feature.
//!
//! kui's `incremental_oracle` module is the oracle's public face: its
//! `set_bypass_caches`, `set_recompute_on_hit` and `checked_hits` read and
//! write the switches and the counter here, so the shaped-text cache and
//! kui's own hooked caches (the layout owner, `Memo`, a boundary's replay)
//! see one setting. Both switches are thread-local and off by default.

use std::cell::Cell;

thread_local! {
    static RECOMPUTE_ON_HIT: Cell<bool> = const { Cell::new(false) };
    static BYPASS_CACHES: Cell<bool> = const { Cell::new(false) };
    static CHECKED_SHAPE: Cell<u64> = const { Cell::new(0) };
}

/// Turn the recompute-on-hit checks on or off for the calling thread.
pub fn set_recompute_on_hit(on: bool) {
    RECOMPUTE_ON_HIT.set(on);
}

/// Whether the recompute-on-hit checks are on for the calling thread.
#[inline]
#[must_use]
pub fn recompute_on_hit() -> bool {
    RECOMPUTE_ON_HIT.get()
}

/// Make every hooked cache miss on the calling thread.
pub fn set_bypass_caches(on: bool) {
    BYPASS_CACHES.set(on);
}

/// Set the bypass switch and return its previous value.
pub fn replace_bypass_caches(on: bool) -> bool {
    BYPASS_CACHES.replace(on)
}

/// Whether the hooked caches are bypassed on the calling thread.
#[inline]
#[must_use]
pub fn bypass_caches() -> bool {
    BYPASS_CACHES.get()
}

/// Count one shape hit the recompute-on-hit check verified.
pub fn count_checked_shape() {
    CHECKED_SHAPE.set(CHECKED_SHAPE.get() + 1);
}

/// The calling thread's checked shape hits since the last
/// [`reset_checked_shape`].
#[must_use]
pub fn checked_shape() -> u64 {
    CHECKED_SHAPE.get()
}

/// Zero the calling thread's checked shape hits.
pub fn reset_checked_shape() {
    CHECKED_SHAPE.set(0);
}
