//! The link between the worker and the UI thread's apply: which publication
//! the UI applied last, and whether the worker waits for that to move.
//!
//! The worker keeps one publication in flight: it fills and pushes only
//! when the UI has applied the last one it pushed, and it frees the keys a
//! publication released only once the UI applied it. Both wait on
//! `applied`. The UI's apply stores it ([`Link::applied_now`]) with no lock.
//!
//! The wake is one flag, `want_wake`, which the worker sets only when it
//! is about to park waiting on an apply (a publication in flight with work
//! behind it, or keys waiting to be freed):
//! - The worker sets the flag, then looks at `applied` again
//!   ([`Link::arm`]). If it moved, it clears the flag and goes on; if not,
//!   it parks in the row table's wait.
//! - The apply stores `applied`, then takes the flag. Only if it was set
//!   does it nudge the row table, which ends the worker's wait (a nudge is
//!   sticky: one that comes before the wait is kept).
//!
//! Either the worker's second look sees the new `applied`, or the apply
//! sees the flag. Every access to the flag is a read-modify-write, so each
//! one reads the newest value and the release and acquire edges chain
//! through them: the proof needs no store-load ordering, which loom does
//! not model (it treats `SeqCst` as `AcqRel`). The apply of a publication
//! with nothing behind it finds the flag clear and nudges nothing, so the
//! common apply takes no lock. `tests/loom_link.rs` runs these atomics.

use crate::sync::{AtomicBool, AtomicU64, Ordering};

/// Wakes a worker parked in the row table's wait: the row table's nudge,
/// behind a type the publications can carry without naming the row type.
pub(crate) trait Nudge: Send + Sync {
    /// End the worker's wait, now or at its next one.
    fn nudge(&self);
}

/// What the worker and the UI's apply share: made once, when the worker is
/// spawned, and carried by every publication it fills.
pub(crate) struct Link {
    /// The sequence number of the last publication the UI applied (0 before
    /// the first).
    applied: AtomicU64,
    /// The worker is parking until `applied` moves: the next apply nudges.
    want_wake: AtomicBool,
    /// The nudges applies sent.
    #[cfg(any(test, feature = "testing"))]
    nudges: AtomicU64,
    /// The row table's nudge.
    nudge: Box<dyn Nudge>,
}

impl Link {
    /// A link that wakes the worker through `nudge`.
    pub(crate) fn new(nudge: Box<dyn Nudge>) -> Self {
        Self {
            applied: AtomicU64::new(0),
            want_wake: AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            nudges: AtomicU64::new(0),
            nudge,
        }
    }

    /// The UI applied publication `seq`: store it, and nudge the worker if
    /// it asked for a wake. One store and one swap when it did not.
    pub(crate) fn applied_now(&self, seq: u64) {
        self.applied.store(seq, Ordering::SeqCst);
        if self.want_wake.swap(false, Ordering::SeqCst) {
            #[cfg(any(test, feature = "testing"))]
            self.nudges.fetch_add(1, Ordering::Relaxed);
            self.nudge.nudge();
        }
    }

    /// The last publication the UI applied.
    pub(crate) fn applied(&self) -> u64 {
        self.applied.load(Ordering::SeqCst)
    }

    /// The worker is about to wait for `applied` to move past `seen` (the
    /// value it last acted on): ask for a wake, then look again. True when
    /// it moved meanwhile: the flag is cleared, and the worker goes on to
    /// what is now due instead of waiting. False: the next apply nudges.
    pub(crate) fn arm(&self, seen: u64) -> bool {
        self.want_wake.swap(true, Ordering::SeqCst);
        if self.applied.load(Ordering::SeqCst) != seen {
            self.want_wake.swap(false, Ordering::SeqCst);
            return true;
        }
        false
    }

    /// How many nudges applies have sent.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn nudges(&self) -> u64 {
        self.nudges.load(Ordering::Relaxed)
    }
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("applied", &self.applied())
            .finish_non_exhaustive()
    }
}
