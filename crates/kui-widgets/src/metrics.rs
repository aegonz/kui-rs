//! What the builder counts, with the `metrics` feature (`kui/metrics`):
//! a build without it keeps no atomic.

use std::sync::atomic::{AtomicU64, Ordering};

/// The node table's refusals since the process started.
static REFUSALS: AtomicU64 = AtomicU64::new(0);

/// How many times the node table has refused the builder since the
/// process started, over every window.
///
/// A refusal is a node the table would not mount (the call named
/// nothing) or new flags it would not take on a rebind (the node kept its
/// old ones).
///
/// A debug build stops at the first; a release build goes on, and this
/// is how one sees that it did. A refused mount is tried again at each
/// Build that names it, and counted again: each try costs the props' box
/// (one allocation) and, unless the node is its parent's last child, an
/// index of the parent's children. Refused flags are counted once: the
/// node keeps its old flags until its props next change, even if what
/// refused them goes away.
#[must_use]
pub fn refusals() -> u64 {
    REFUSALS.load(Ordering::Relaxed)
}

/// Count one refusal (the builder's `refused`, off the frame's path).
pub(crate) fn note_refusal() {
    REFUSALS.fetch_add(1, Ordering::Relaxed);
}
